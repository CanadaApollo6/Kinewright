mod audio_planning;
mod color_looks;
#[path = "dialogue_tools/server.rs"]
mod dialogue_dispatch;
#[path = "interchange.rs"]
mod interchange;
mod media_analysis;
mod schemas;
mod storyboards;
mod tracking;

pub use self::audio_planning::MIX_MEASUREMENT_SAMPLE_RATE;
#[cfg(test)]
use self::audio_planning::{
    ROOM_TONE_FILL_SAMPLE_RATE, clamp_fade_pair, clip_window_levels, dialogue_spoken_spans,
    ducking_curve, ducking_flat_spans, ducking_key_bounds, ducking_measurement_windows,
    ducking_settings, ducking_windows, gating_block_project_frames, is_au5_repair_node,
    milliseconds_to_project_frames, normalization_bus, normalization_context,
    repair_minimum_learn_project_frames, room_tone_fill_clip, room_tone_skip_reason,
    room_tone_store_error_result, static_audio_effect,
};
use self::color_looks::{
    color_scope_error_result, lut_error_detail, lut_error_field, lut_revision_conflict,
    lut_tool_error,
};
#[cfg(test)]
use self::color_looks::{lut_error_field_start, lut_store_error_result, scope_data};
pub(crate) use self::media_analysis::render_mix_spectrum_point;
use self::media_analysis::{DEFAULT_MINIMUM_SILENCE_FRAMES, DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS};
#[cfg(test)]
use self::media_analysis::{
    DialoguePacingSettings, dialogue_filler_bridges, dialogue_keep_ranges, transcript_word_matches,
};
use self::schemas::{
    AnalysisStatusArgs, AudioDuckingPlanArgs, AudioLevelsArgs, AudioNormalizationPlanArgs,
    AudioSpectrumArgs, BeatMontagePlanArgs, BeatPacingPlanArgs, BeatsArgs, CancelAnalysisArgs,
    CapabilityArgs, CapabilitySearchArgs, CaptionCorrectionPlanArgs, CaptionIntent,
    CaptionListArgs, CaptureRoomToneArgs, ClearMediaCacheArgs, ClipFadesPlanArgs, ClipInfoArgs,
    CommitEditPlanArgs, ConvertLegacyLookArgs, CutNeighborhoodsArgs, DeliveryConformanceArgs,
    DeliveryStoryboardArgs, DialogueAssemblyPlanArgs, DialogueRepairPlanArgs, DiscardEditPlanArgs,
    EditPlanArgs, EditorialReadinessArgs, ExportJobArgs, FrameAtArgs, GetIncidentsArgs,
    ImportLutAssetArgs, ImportMediaArgs, InspectGradeMatteArgs, InvokeCapabilityArgs,
    MediaSearchArgs, MusicFitPlanArgs, MusicStructureArgs, PrepareEditPlanArgs, ProposeFixArgs,
    QueueExportArgs, RelinkMediaArgs, RequestAnalysisArgs, ResolveIncidentArgs,
    ResolveIncidentOutcome, RoomToneFillPlanArgs, SceneChangesArgs, ShotBoardCandidateSelection,
    SilencesArgs, SourceInfoArgs, SourceProgramEditArgs, SourceShotBoardArgs, SourceStoryboardArgs,
    SpeakerMulticamPlanArgs, StoryboardArgs, StyledCaptionsArgs, TimelineBeatsArgs,
    TimelineDerivedArgs, TimelineSilencesArgs, TrackMaskArgs, TrackMatteWindowArgs,
    TrackReframeArgs, TranscriptArgs, TranscriptPageArgs, TranscriptRangeArgs, TranscriptsArgs,
    VideoScopesArgs, caption_position, compact_commit_edit_plan_tool,
    compact_discard_edit_plan_tool, compact_get_capability_tool, compact_get_timeline_state_tool,
    compact_invoke_capability_tool, compact_prepare_edit_plan_tool,
    compact_search_capabilities_tool, inspector_tools, open_capabilities, read_only_annotations,
    search_capability_queries,
};
#[cfg(test)]
use self::schemas::{
    BeatMontageAnchorRepairArgs, BeatMontageSelectArgs, CaptionCorrection,
    decode_plan_operation_value,
};
#[cfg(test)]
use self::storyboards::{
    SHOT_BOARD_MAX_CANDIDATES, STORYBOARD_MAX_FRAMES, coverage_candidate_positions,
    rgba_mean_absolute_difference_basis_points, storyboard_sample_frames,
};
use self::storyboards::{STORYBOARD_GUTTER, compose_contact_sheet};
#[cfg(test)]
pub(crate) use self::tracking::encode_reframe_subject_provenance;
#[cfg(test)]
use self::tracking::{
    LayerTransform, RegionTrackingRequest, layer_subject_bounds, layer_unit_to_basis_points,
    layer_unit_to_percent, matte_track_box_percent, matte_track_centre_basis_points,
    pixel_to_basis_points, pixel_to_percent, resolve_layer_transform_at,
    resolve_static_layer_transform, track_region, tracked_box_percent, tracked_centre_layer_unit,
    tracked_subject_focus_constraint, tracking_isolation, tracking_sample_frames,
};
use self::tracking::{
    MATTE_INVERT_PARAMETER, MATTE_TRACK_DEAD_ZONE_BASIS_POINTS, MATTE_TRACK_MAX_STEP_BASIS_POINTS,
    MATTE_TRACKING_BOUNDARY,
};
#[cfg(any(test, feature = "eval-harness"))]
pub(crate) use self::tracking::{
    ReframeSubjectProvenance, TrackedSubjectBounds, decode_reframe_subject_provenance,
};

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fmt::Write as _,
    future::Future,
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, RwLock,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD as BASE64, URL_SAFE_NO_PAD},
};
use image::{ColorType, ImageEncoder as _, codecs::png::PngEncoder};
use kinewright_core::{AgentCancel, RecordProposalError, truncate_to_serialized_bytes};
use kinewright_core::{
    AgentEvent, Analysis, AnalysisKind, AssetId, AssetSilences, AssetTranscript, AudioBusId,
    AutomationCurve, BeatMontageCadenceContract, BeatMontageSelect, BeatStatus, CaptionCue,
    CaptionMotion, CaptionPreset, Clip, ClipContent, ClipId, ColorNodeKind, ColorProvenance,
    ColorSourceError, Command, DeliveryAspect, DeliveryEncodeDepth, DeliveryProfile,
    DeliveryVariant, Document, Effect, EffectId, Event, Export, ExportCancellation,
    INVESTIGATOR_EXPLANATION_CEILING_BYTES, INVESTIGATOR_MAX_PROPOSAL_OPERATIONS, Incident,
    IncidentId, IncidentLog, IncidentOutcome, IncidentProposal, IncidentState, IncidentTelemetry,
    Keyframe, KeyframeInterpolation, LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS, LutAsset,
    MUSIC_STRUCTURE_DEFAULT_METER_BEATS, MUSIC_STRUCTURE_DEFAULT_PHRASE_BARS, Marker, MarkerId,
    MediaAsset, MediaAvailabilityKind, MediaCacheFamily, MediaCacheInventory, MediaKind,
    MixLevelRequest, MixSpectrumPoint, MixSpectrumRequest, MixWindowRequest, Operation, ParamValue,
    Playback, Query, QueryResult, ReframeFocusBounds, RelinkCandidate, SceneStatus, SilenceStatus,
    SpeakerAngleAssignment, SpeakerMulticamSettings, SubjectCenterBasisPointSample,
    SubjectFocusBasisPointConstraint, SubjectReframeSettings, SyncGroupId,
    TRACK_AUTOMATION_PARAMETERS, ThreePointMode, TimeCode, TimelineBeat, TimelineBeatAnalysisState,
    TimelineRevision, TimelineSceneChange, TimelineSilenceSpan, TitlePosition, Track, TrackId,
    TrackKind, TranscriptStatus, animated_caption_operations_at, apply_batch,
    authored_caption_cues, beat_montage_plan, beat_montage_plan_near_anchors_with_report,
    beat_montage_plan_with_anchors, beat_pacing_plan, caption_cues, dedup_timeline_words,
    delivery_conformance, document_for_delivery_profile, document_for_delivery_variant,
    is_filler_word, map_source_range_to_project, music_fit_plan_with_end_anchor,
    music_structure_analysis, plan_speaker_multicam,
    plan_subject_reframe_basis_points_with_containment, qa_document,
    validate_beat_montage_plan_cadence,
};
#[cfg(test)]
use kinewright_core::{AudioBus, AudioLoudness, TimelineTranscriptWord};
use kinewright_project::operation_actor::Core;
use rmcp::{
    ErrorData as McpError, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
        JsonObject, JsonRpcError, JsonRpcMessage, JsonRpcResponse, ListToolsResult,
        PaginatedRequestParams, RequestId, ServerCapabilities, ServerInfo, ServerJsonRpcMessage,
        ServerResult, Tool, ToolAnnotations,
    },
    service::RequestContext,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use schemars::JsonSchema;
use serde::Deserialize;
use thiserror::Error;
use tokio::sync::oneshot;

use crate::{
    audio_qc_tool::{AUDIO_QC_DESCRIPTION, AudioQcArgs, AudioQcRefusal, get_audio_qc},
    audio_repair_tool::{
        AUDIO_REPAIR_DESCRIPTION, AudioRepairArgs, AudioRepairRefusal, get_audio_repair,
    },
    color_qc_tool::{COLOR_QC_DESCRIPTION, ColorQcArgs, get_color_qc},
    color_scopes::{
        AnalyzeColorShotArgs, PlanShotMatchArgs, ScopeError, VideoScopesV2Args, analyze_color_shot,
        plan_shot_match, video_scopes_v2,
    },
    color_status::{
        CC1_STAGE_NAMES, ColorContextArgs, ColorCurvesPlanArgs, ColorNodePlan, ColorNodePlanError,
        ColorProofError, ColorWheelsPlanArgs, LegacyLookConversion, LookAssetContext,
        LookComparison, LutNodePlanArgs, MatteComparison, PrimaryCorrectionPlanArgs,
        PrimaryPlanError, RenderColorProofArgs, SecondaryCorrectionPlanArgs,
        active_layer_source_classification, color_context_value_with_assumptions,
        color_context_value_with_options, color_curves_request_summary, color_node_manifest,
        color_wheels_parameter_summary, effect_chain_manifest, legacy_look_conversion,
        legacy_stage_warnings, look_assets_value, lut_node_parameter_summary,
        matte_legend_reference, plan_color_curves, plan_color_wheels, plan_creative_look,
        plan_primary_correction, plan_secondary_correction, plan_technical_lut,
        primary_parameter_summary, raw_only_conflict,
    },
    export_queue::{
        ExportJobId, ExportJobRecord, ExportQueue, ExportQueueError, QueueExportRequest,
        media_refusal_code,
    },
    motion::{MotionPlanArgs, MotionPlanError},
    render::{
        TranscriptCursor, cuttable_timeline_silences, render_asset_scene_changes,
        render_asset_silences, render_asset_transcript, render_clip_info,
        render_timeline_scene_changes, render_timeline_silences, render_timeline_state,
        render_transcript_page, track_kind_name,
    },
    runtime::{
        CapabilityDescriptor, CapabilityKind, PreparedEditPlan, PreparedPlanId, PreparedPlanStore,
        ToolSurfaceMetrics, capabilities, decode_plan_operations, is_invocable_capability,
        search_capabilities,
    },
    schema::{SchemaError, decode_operation, operation_tool_name, operation_tools, schema_object},
};

const THUMBNAIL_MAX_WIDTH: u32 = 512;
const MEDIA_PREVIEW_MAX_WIDTH: u32 = 1_280;
const DEFAULT_CONFIRMATION_TIMEOUT: Duration = Duration::from_mins(1);
/// The investigator broker's deadline (IN2 §4.6 rule 28).
pub const INVESTIGATOR_BROKER_TIMEOUT: Duration = Duration::from_secs(5);
/// The Tokio worker count an investigator server's runtime is built with
/// (IN2 §3.3 rule 13, §10 figure 5).
///
/// Probe-2 measured the marginal cost of one more `McpServer` at **+22 OS
/// threads** on a 20-CPU machine — `new_multi_thread`'s default one worker per
/// CPU, plus the runtime driver, plus the branch `Core` actor. The scaling
/// term is threads and it is proportional to the CPU count, so the answer is
/// to bound the runtime rather than to lower the concurrent-session cap: two
/// workers cut about eighteen of the twenty-two and make the cap of two a
/// policy choice instead of a resource one.
pub const INVESTIGATOR_WORKER_THREADS: usize = 2;

/// The default Tokio worker count for every MCP server runtime.
///
/// Probe-2 measured one more `McpServer` at **+22 OS threads** on a 20-CPU
/// machine with `new_multi_thread`'s default of one worker per CPU. Every
/// `tools/call` already runs on the blocking pool
/// (`tokio::task::spawn_blocking` in `ServerHandler::call_tool`) and the
/// export queue owns a dedicated worker thread, so the async workers only
/// drive the streamable-HTTP transport: two is enough, and an explicit
/// override still wins (see [`INVESTIGATOR_WORKER_THREADS`]).
const DEFAULT_WORKER_THREADS: usize = 2;

/// Resolve the Tokio worker count for one server runtime: an explicit
/// override wins, otherwise the bounded [`DEFAULT_WORKER_THREADS`].
#[must_use]
fn resolve_worker_threads(worker_threads: Option<usize>) -> usize {
    worker_threads.unwrap_or(DEFAULT_WORKER_THREADS)
}

fn task_edit_error(name: &str, error: &str) -> String {
    if matches!(
        name,
        "prepare_edit_plan" | "commit_edit_plan" | "undo_task_edit" | "redo_task_edit"
    ) && crate::orchestration::tasks::is_liveness_refusal(error.split(':').next().unwrap_or(""))
    {
        format!("consent_liveness: {error}")
    } else {
        error.into()
    }
}

/// Build one server's Tokio runtime with its resolved worker count.
///
/// Split out of `run_server` so the default/override contract is pinned
/// against the runtime's own metrics instead of only against the resolver.
///
/// # Panics
///
/// Panics when the Tokio runtime cannot start, exactly as `run_server`'s
/// inlined builder did.
#[must_use]
fn build_server_runtime(worker_threads: Option<usize>) -> tokio::runtime::Runtime {
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder
        .enable_all()
        .thread_name("kinewright-mcp-worker")
        .worker_threads(resolve_worker_threads(worker_threads));
    builder
        .build()
        .expect("Kinewright MCP Tokio runtime must start")
}

/// How long a server asked to stop waits for a client that is still connected
/// (erratum D-R67).
///
/// `axum`'s graceful shutdown otherwise waits for the connection to close on
/// its own, which for a streamable-HTTP MCP client nobody closed was measured
/// at **300 s** — five minutes of a blocked [`McpServer::shutdown`] on
/// whatever thread called it. Two seconds is long enough for an in-flight
/// `tools/call` to land and short enough that a mis-ordered teardown is a
/// hiccup rather than a hang.
const GRACEFUL_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);

/// The registry capabilities an investigator session may not invoke, derived
/// from a complete side-effect inventory (IN2 §6 rule 2).
///
/// `SessionConfig.tool_names` is an allowlist passed to the harness **CLI**,
/// while the server applies one global filter for everybody
/// (`Self::served_tools`), so a CLI allowlist alone leaves every registry
/// capability reachable *through* `invoke_capability`. This list is consulted
/// beside the existing `is_invocable_capability` check, and it is a field on
/// the handler rather than a predicate because `is_invocable_capability` is a
/// free function with no session context.
///
/// **The inventory it is derived from, printed so it can be checked rather
/// than trusted.** The question, for every capability a session can reach:
/// *does its effect land outside the branch document?*
///
/// | capability | effect outside the branch document | denied? |
/// | --- | --- | :-: |
/// | `clear_media_cache` | deletes the shared media cache | **yes** |
/// | `import_lut_asset` | copies bytes under the project directory | **yes** (also brokered) |
/// | `convert_legacy_look` | copies bytes under the project directory | **yes** (also brokered) |
/// | `capture_room_tone` | writes 48 kHz samples under the project directory | **yes** (also brokered) |
/// | `queue_export` | writes or overwrites an output file | **yes** (also brokered on `overwrite`) |
/// | `resolve_incident` | writes the person's live incident log | **yes** |
/// | `cancel_export` | cancels the person's **running** export job | **yes** |
/// | `cancel_analysis` | cancels the person's **running** analysis | **yes** |
/// | `request_analysis` | starts analysis work on the shared engine | **yes** |
/// | `import_media` / `relink_media` | probes a filesystem path and **enqueues four analysis jobs on the live engine** (`Self::request_asset_analysis`); the document effect is branch-local | **no** — deliberately allowed, bounded by the session's wall-time budget |
/// | `render_color_proof`, `get_frame_at`, `get_video_scopes*`, `track_*` and about a dozen `get_*` readers | decode work, shared-cache writes, CPU, and the same opportunistic analysis requests | **no** — deliberately allowed, bounded by the session's wall-time budget |
/// | `apply_edit_plan` and the four generated destructive operation tools | — | **no entry needed**: `is_invocable_capability` already refuses all five |
///
/// The last three of the nine are the ones a shorter list misses: they are
/// registry capabilities, they pass `is_invocable_capability`, they are not
/// `Operation`s so the proposal's destructive check never sees them, they are
/// not brokered so the broker never sees them, and an investigator server is
/// handed *the project's own* `Arc<dyn Export>` and `Arc<dyn Analysis>` — so
/// without them an investigator session could cancel the person's running
/// export.
///
/// **Erratum D-R66 — what denying `request_analysis` does and does not buy.**
/// IN2 §6 rule 2's printed inventory calls `import_media`/`relink_media`
/// *"read-only"*, and that is false in this crate: `import_media` reaches
/// `Self::apply_operation_analyzing(.., true)`, which on a successful
/// `Operation::AddAsset` calls `Self::request_asset_analysis`, which fires
/// transcription, silence, scene and beat detection on the **shared** engine;
/// `relink_media` does the same, and about a dozen `get_*` readers request
/// analysis opportunistically. So denying `request_analysis` bounds the
/// **explicit** request and not the implicit ones.
///
/// The answer is deliberately **not** to widen the denylist. Reading the
/// project is the whole purpose of a session; analysis is idempotent, is
/// cancellable, and is bounded by the session's wall-time budget, and a
/// session that cannot read a transcript cannot investigate an audio
/// incident. What changes is the two rows above, which now say what actually
/// happens rather than claiming a purity the code does not have.
///
/// The rows marked **yes** are parsed straight out of this comment by
/// `in2_the_denylist_refuses_nine_capabilities_through_invoke_capability`, so
/// a capability added to the inventory and forgotten in the list below fails
/// that test rather than passing silently.
pub const INVESTIGATOR_CAPABILITY_DENYLIST: [&str; 9] = [
    "clear_media_cache",   // destructiveHint, not a carrier
    "import_lut_asset",    // destructiveHint, not a carrier
    "convert_legacy_look", // destructiveHint, not a carrier
    "capture_room_tone",   // destructiveHint, not a carrier
    "queue_export",        // destructiveHint, not a carrier
    "resolve_incident",    // IN2 §4.5 rule 23: only the app records an outcome
    "cancel_export",       // acts on the live application's queue, not the branch
    "cancel_analysis",     // acts on the live application's engine, not the branch
    "request_analysis",    // starts work on the live application's engine
];

/// What an investigator server knows about the incident it belongs to.
///
/// **Erratum D-R62.** IN2 §3.3 rule 13 gives `start_investigator_session` the
/// six arguments of `start_isolated_with_exporter_project_path_and_incidents`
/// plus a denylist and a worker count, and then has it build
/// `ConfirmationBroker::for_incident(…, incident)` — naming no argument the
/// incident id could come from. `propose_fix` needs one thing more: §4.2
/// rule 9's `base_revision` is *the live revision `spawn_at` seeded the branch
/// at*, which the branch core does not remember and which its current counter
/// is not (an edit moves the counter and not the seed). Both are facts the
/// application already holds — it built the branch with
/// `TimelineBranch::new_at(name, base_revision, document)` — so they travel
/// together in one argument rather than as two loose ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvestigatorSessionContext {
    /// The incident this session is working on. Every
    /// [`ConfirmationRequest`] this server's broker raises carries it.
    pub incident: IncidentId,
    /// The **live** revision the branch core was spawned at.
    pub base_revision: TimelineRevision,
}

mod task_confirmation;
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfirmationRequest {
    pub id: u64,
    pub tool_name: String,
    pub description: String,
    /// The incident an investigator session is working on, when this broker
    /// belongs to one. `None` for every chat-panel and eval broker
    /// (IN2 §4.6 rule 24).
    ///
    /// **The broker stamps it and the six `confirm(` sites do not change.**
    /// Attributing a request to its incident at the one place that constructs
    /// requests is route (a) of IN1 §13 D6 executed at one site instead of
    /// eight, and it is why the 97 test constructions of
    /// [`ConfirmationBroker`] do not move either.
    pub incident: Option<IncidentId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ConfirmationDecision {
    Approved,
    Rejected(String),
}

#[cfg(test)]
type TaskConfirmationHook = Arc<Mutex<Option<Arc<dyn Fn() + Send + Sync>>>>;
#[cfg(test)]
type TaskBindingHook = Arc<Mutex<Option<Arc<dyn Fn(&mut serde_json::Value) + Send + Sync>>>>;
#[derive(Clone)]
pub struct ConfirmationBroker {
    task_pending: Arc<Mutex<HashMap<u64, String>>>,
    #[cfg(test)]
    pub(crate) task_hook: TaskConfirmationHook,
    #[cfg(test)]
    pub(crate) task_binding_hook: TaskBindingHook,
    requests_tx: crossbeam_channel::Sender<ConfirmationRequest>,
    requests_rx: crossbeam_channel::Receiver<ConfirmationRequest>,
    pending: Arc<Mutex<HashMap<u64, crossbeam_channel::Sender<ConfirmationDecision>>>>,
    next_id: Arc<AtomicU64>,
    timeout: Duration,
    /// See [`ConfirmationRequest::incident`]. Set once, at construction.
    incident: Option<IncidentId>,
}

impl Default for ConfirmationBroker {
    fn default() -> Self {
        Self::with_timeout(DEFAULT_CONFIRMATION_TIMEOUT)
    }
}

impl ConfirmationBroker {
    #[must_use]
    pub fn with_timeout(timeout: Duration) -> Self {
        Self::build(timeout, None)
    }

    /// A broker whose every request is attributed to one incident
    /// (IN2 §4.6 rule 25).
    ///
    /// The investigator's broker is built with a **5 s** timeout rather than
    /// the 60 s default, so a pump that has stopped cannot hold an MCP handler
    /// thread for a minute. Nothing a person sees is behind this broker — it
    /// is drained by the session's own pump and rendered nowhere — so no
    /// person-facing deadline is created, and the session's wall-time budget
    /// stays the only clock on a session.
    #[must_use]
    pub fn for_incident(timeout: Duration, incident: IncidentId) -> Self {
        Self::build(timeout, Some(incident))
    }

    fn build(timeout: Duration, incident: Option<IncidentId>) -> Self {
        let (requests_tx, requests_rx) = crossbeam_channel::unbounded();
        Self {
            task_pending: Arc::default(),
            #[cfg(test)]
            task_hook: Arc::default(),
            #[cfg(test)]
            task_binding_hook: Arc::default(),
            requests_tx,
            requests_rx,
            pending: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            timeout,
            incident,
        }
    }

    /// The incident every request from this broker is attributed to.
    #[must_use]
    pub const fn incident(&self) -> Option<IncidentId> {
        self.incident
    }

    #[must_use]
    pub fn pending_requests(&self) -> Vec<ConfirmationRequest> {
        self.requests_rx
            .try_iter()
            .filter(|request| self.is_pending(request.id))
            .collect()
    }

    #[must_use]
    pub fn is_pending(&self, id: u64) -> bool {
        self.pending
            .lock()
            .is_ok_and(|pending| pending.contains_key(&id))
    }

    #[must_use]
    pub fn approve(&self, id: u64) -> bool {
        self.resolve(id, ConfirmationDecision::Approved)
    }

    pub fn reject(&self, id: u64, reason: impl Into<String>) -> bool {
        self.resolve(id, ConfirmationDecision::Rejected(reason.into()))
    }

    pub fn reject_all(&self, reason: impl Into<String>) {
        let mut bound = self
            .task_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        bound.clear();
        let reason = reason.into();
        let pending = self
            .pending
            .lock()
            .map(|mut pending| {
                pending
                    .drain()
                    .map(|(_, sender)| sender)
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for sender in pending {
            let _ = sender.send(ConfirmationDecision::Rejected(reason.clone()));
        }
    }

    fn resolve(&self, id: u64, decision: ConfirmationDecision) -> bool {
        let bound = self
            .task_pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if bound.contains_key(&id) {
            return false;
        }
        let sender = self
            .pending
            .lock()
            .ok()
            .and_then(|mut pending| pending.remove(&id));
        sender.is_some_and(|sender| sender.send(decision).is_ok())
    }

    /// Raise one confirmation and block until it is answered, rejected or
    /// times out.
    ///
    /// `pub(crate)` since IN2 so the session pump's own tests can raise a real
    /// request on a real broker rather than mime one (IN2 §9.1 items 17–18).
    pub(crate) fn confirm(&self, tool_name: &str, description: String) -> Result<(), String> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (decision_tx, decision_rx) = crossbeam_channel::bounded(1);
        self.pending
            .lock()
            .map_err(|_| "confirmation broker stopped".to_owned())?
            .insert(id, decision_tx);
        if self
            .requests_tx
            .send(ConfirmationRequest {
                id,
                tool_name: tool_name.to_owned(),
                description,
                incident: self.incident,
            })
            .is_err()
        {
            if let Ok(mut pending) = self.pending.lock() {
                pending.remove(&id);
            }
            return Err("confirmation broker stopped".to_owned());
        }
        let decision = decision_rx.recv_timeout(self.timeout);
        if let Ok(mut pending) = self.pending.lock() {
            pending.remove(&id);
        }
        match decision {
            Ok(ConfirmationDecision::Approved) => Ok(()),
            Ok(ConfirmationDecision::Rejected(reason)) => Err(reason),
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => {
                Err("confirmation timed out".to_owned())
            }
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                Err("confirmation was interrupted".to_owned())
            }
        }
    }
}

#[derive(Debug, Error)]
pub enum McpServerError {
    #[error("could not bind the Kinewright MCP server: {0}")]
    Bind(#[source] std::io::Error),
    #[error("could not configure the Kinewright MCP listener: {0}")]
    Listener(#[source] std::io::Error),
    #[error("could not start the Kinewright MCP server thread: {0}")]
    Thread(#[source] std::io::Error),
    #[error("could not start the Kinewright export queue: {0}")]
    ExportQueue(#[from] ExportQueueError),
    #[error("could not build the Kinewright tool surface: {0}")]
    Schema(#[from] SchemaError),
}

/// The one [`IncidentLog`] a project session shares with every MCP server it
/// owns, in the shape the saved-project-path handle already uses (IN1 §5.1
/// rule 2).
///
/// The application hands each of a project's servers **that project's** handle
/// and no other's, so the agent in the chat panel reads exactly the incidents
/// the person sees. Every constructor that does not take one defaults to a
/// fresh empty log, so no existing call site changes (IN1 §5.1 rule 3).
pub type IncidentLogHandle = Arc<RwLock<IncidentLog>>;

pub struct McpServer {
    dialogue_measurements: crate::dialogue_tools::ProviderSlot,
    result_sizes: Arc<Mutex<crate::runtime::ResultSizeMetrics>>,
    #[cfg(feature = "eval-harness")]
    ja_request_counts: Arc<[std::sync::atomic::AtomicU64; 2]>,
    endpoint: String,
    confirmations: ConfirmationBroker,
    /// The saved project file path this session owns, or `None` for a project
    /// that has never been saved (CC4 §2.2).
    ///
    /// The LUT store root is `<dir>/<stem>.kinewright-assets` and is
    /// **derived from this path at runtime and never stored**, so publishing
    /// the project path is what lets `import_lut_asset`, `list_look_assets`,
    /// the `color_nodes` manifests, and the export preflight resolve a look's
    /// bytes. Shared with the export queue so both see the same project.
    project_path: Arc<RwLock<Option<PathBuf>>>,
    /// The session's incident log, shared with every server in the same
    /// project session (IN1 §6.5 rule 22).
    incidents: IncidentLogHandle,
    tool_surface_metrics: ToolSurfaceMetrics,
    export_queue: Option<ExportQueue>,
    shutdown: Option<oneshot::Sender<()>>,
    thread: Option<thread::JoinHandle<()>>,
}

enum HostHistoryPolicy {
    Ordinary,
    Task(
        crate::orchestration::tasks::TaskEndpoint,
        Option<crate::writer_host::task_mcp::TaskMcp>,
    ),
}
impl McpServer {
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn test_dialogue_measurements(
        &self,
    ) -> Option<Arc<dyn crate::dialogue_tools::DialogueMeasurements>> {
        self.dialogue_measurements
            .read()
            .unwrap()
            .as_ref()
            .map(Arc::clone)
    }
    /// Authenticated isolated endpoint for one host-owned session. File/media operations
    /// without pinned capabilities are refused before dispatch, including asset dependencies.
    pub(crate) fn start_host_isolated(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        project: &str,
        roots: crate::writer_host::SessionRoots,
    ) -> Result<Self, crate::writer_host::HostError> {
        Self::start_host_endpoint(
            core,
            playback,
            analysis,
            project,
            roots,
            HostHistoryPolicy::Ordinary,
        )
    }
    pub(crate) fn start_task_isolated(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        project: &str,
        roots: crate::writer_host::SessionRoots,
        endpoint: crate::orchestration::tasks::TaskEndpoint,
        control: Option<crate::writer_host::task_mcp::TaskMcp>,
    ) -> Result<Self, crate::writer_host::HostError> {
        Self::start_host_endpoint(
            core,
            playback,
            analysis,
            project,
            roots,
            HostHistoryPolicy::Task(endpoint, control),
        )
    }
    fn start_host_endpoint(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        project: &str,
        roots: crate::writer_host::SessionRoots,
        history_policy: HostHistoryPolicy,
    ) -> Result<Self, crate::writer_host::HostError> {
        use crate::writer_host::{HOST_PROTOCOL, HostAuth, HostBootstrap, HostEndpoint};
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        listener.set_nonblocking(true)?;
        let endpoint = format!("http://{address}/mcp");
        let auth = HostBootstrap {
            endpoint: HostEndpoint {
                address,
                project: project.into(),
                protocol: HOST_PROTOCOL,
            },
            auth: HostAuth::generate()?,
            roots,
        };
        let confirmations = ConfirmationBroker::default();
        let project_path = Arc::new(RwLock::new(None));
        let incidents = Arc::new(RwLock::new(IncidentLog::default()));
        let mut handler = KinewrightMcp::configured(
            core,
            playback,
            analysis,
            None,
            confirmations.clone(),
            false,
            Arc::clone(&project_path),
            Arc::clone(&incidents),
        );
        handler.host_scoped = true;
        *handler.dialogue_measurements.write().map_err(|_| {
            crate::writer_host::HostError::Protocol("dialogue measurements unavailable".into())
        })? = Some(Arc::new(crate::dialogue_measurements::UnmeasuredDialogue));
        match history_policy {
            HostHistoryPolicy::Ordinary => {}
            HostHistoryPolicy::Task(endpoint, control) => {
                handler.task_control = control.map(|c| c.with_confirmations(confirmations.clone()));
                handler = handler.with_task_endpoint(endpoint);
            }
        }
        let tool_surface_metrics =
            ToolSurfaceMetrics::measure(&KinewrightMcp::served_tools().map_err(|_| {
                crate::writer_host::HostError::Protocol("MCP tool schema unavailable".into())
            })?);
        let dialogue_measurements = Arc::clone(&handler.dialogue_measurements);
        let result_sizes = Arc::clone(&handler.result_sizes);
        #[cfg(feature = "eval-harness")]
        let ja_request_counts = Arc::clone(&handler.ja_request_counts);
        let (shutdown, shutdown_rx) = oneshot::channel();
        let server_thread = thread::Builder::new()
            .name("kinewright-host-mcp".into())
            .spawn({
                let auth = auth.clone();
                move || run_server(listener, handler, shutdown_rx, None, Some(auth))
            })?;
        crate::writer_host::register_mcp(&endpoint, auth);
        Ok(Self {
            dialogue_measurements,
            result_sizes,
            #[cfg(feature = "eval-harness")]
            ja_request_counts,
            endpoint,
            confirmations,
            project_path,
            incidents,
            tool_surface_metrics,
            export_queue: None,
            shutdown: Some(shutdown),
            thread: Some(server_thread),
        })
    }
    /// Start the loopback MCP server for the live core and media engine.
    ///
    /// # Errors
    ///
    /// Returns an MCP server error when the listener or server thread cannot start.
    pub fn start(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
    ) -> Result<Self, McpServerError> {
        Self::start_with_broker(core, playback, analysis, ConfirmationBroker::default())
    }

    /// Start the live MCP server with agent-accessible delivery exports.
    ///
    /// # Errors
    ///
    /// Returns an MCP server error when the listener, export worker, or server thread cannot start.
    pub fn start_with_exporter(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        exporter: Arc<dyn Export>,
    ) -> Result<Self, McpServerError> {
        Self::start_configured(
            core,
            playback,
            analysis,
            Some(exporter),
            ConfirmationBroker::default(),
            true,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
            &[],
            None,
        )
    }

    /// Start a branch-scoped MCP server whose edits and proof renders never
    /// replace the live playback document.
    ///
    /// # Errors
    ///
    /// Returns an MCP server error when the listener or server thread cannot start.
    pub fn start_isolated(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
    ) -> Result<Self, McpServerError> {
        Self::start_isolated_with_project_path(
            core,
            playback,
            analysis,
            Arc::new(RwLock::new(None)),
        )
    }

    /// Start a branch-scoped MCP server that shares the project session's
    /// saved-project-path handle (CC4 §2.2, §8).
    ///
    /// A branch server derives its own LUT store root from this handle, so a
    /// branch created with a fresh `None` handle is store-blind: every CC4
    /// availability surface reports `unknown_no_store` for imported assets and
    /// `import_lut_asset` reports `project_not_saved`, even on a saved
    /// project. Callers that own a project session should pass
    /// [`McpServer::project_path_handle`] from the live server (or the same
    /// `Arc` the session publishes into with
    /// [`McpServer::set_project_path`]), so a later Save As reaches every
    /// branch without republishing.
    ///
    /// In the application this is `chat_ui.rs`'s `AgentThread::new` and
    /// `AgentThread::replace_branch`, which start every branch server with the
    /// session's own `agent_project_path` handle.
    /// `ProjectSession::publish_project_path_to_agents` then writes that one
    /// shared handle, so a Save As reaches every branch at once and no branch
    /// is ever store-blind, not even for the frame it was created in.
    ///
    /// # Errors
    ///
    /// Returns an MCP server error when the listener or server thread cannot start.
    pub fn start_isolated_with_project_path(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        project_path: Arc<RwLock<Option<PathBuf>>>,
    ) -> Result<Self, McpServerError> {
        Self::start_configured(
            core,
            playback,
            analysis,
            None,
            ConfirmationBroker::default(),
            false,
            project_path,
            Arc::new(RwLock::new(IncidentLog::default())),
            &[],
            None,
        )
    }

    /// Start a branch-scoped MCP server with serial exports of immutable branch snapshots.
    ///
    /// # Errors
    ///
    /// Returns an MCP server error when the listener, export worker, or server thread cannot start.
    pub fn start_isolated_with_exporter(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        exporter: Arc<dyn Export>,
    ) -> Result<Self, McpServerError> {
        Self::start_isolated_with_exporter_and_project_path(
            core,
            playback,
            analysis,
            exporter,
            Arc::new(RwLock::new(None)),
        )
    }

    /// Start a branch-scoped MCP server with branch-snapshot exports that
    /// shares the project session's saved-project-path handle.
    ///
    /// See [`McpServer::start_isolated_with_project_path`] for why a branch
    /// server needs the handle at all.
    ///
    /// # Errors
    ///
    /// Returns an MCP server error when the listener, export worker, or server thread cannot start.
    pub fn start_isolated_with_exporter_and_project_path(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        exporter: Arc<dyn Export>,
        project_path: Arc<RwLock<Option<PathBuf>>>,
    ) -> Result<Self, McpServerError> {
        Self::start_configured(
            core,
            playback,
            analysis,
            Some(exporter),
            ConfirmationBroker::default(),
            false,
            project_path,
            Arc::new(RwLock::new(IncidentLog::default())),
            &[],
            None,
        )
    }

    /// Start a branch-scoped MCP server with branch-snapshot exports that
    /// shares **both** the project session's saved-project-path handle and its
    /// [`IncidentLog`] (IN1 §5.1 rule 3).
    ///
    /// This is the one constructor that takes an incident log. Every other
    /// constructor keeps its signature and defaults the handle to a fresh
    /// empty log, so no existing call site changes; a caller that owns a
    /// project session passes the session's own handle here, and the agent in
    /// that session's chat panel then reads exactly the incidents the person
    /// sees — and no other project's.
    ///
    /// # Errors
    ///
    /// Returns an MCP server error when the listener, export worker, or server thread cannot start.
    pub fn start_isolated_with_exporter_project_path_and_incidents(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        exporter: Arc<dyn Export>,
        project_path: Arc<RwLock<Option<PathBuf>>>,
        incidents: IncidentLogHandle,
    ) -> Result<Self, McpServerError> {
        Self::start_configured(
            core,
            playback,
            analysis,
            Some(exporter),
            ConfirmationBroker::default(),
            false,
            project_path,
            incidents,
            &[],
            None,
        )
    }

    /// Start the **investigator** server for one incident: a branch-scoped
    /// server that shares the project's saved-project-path handle and its
    /// [`IncidentLog`], refuses the nine denied capabilities, attributes every
    /// confirmation to `incident`, and runs on a bounded Tokio runtime
    /// (IN2 §3.3 rule 13).
    ///
    /// The eighth public constructor. It exists rather than two more arguments
    /// on [`Self::start_isolated_with_exporter_project_path_and_incidents`]
    /// because that one is called from two chat-panel sites that must not gain
    /// arguments they would always pass empty.
    ///
    /// The broker is built with [`INVESTIGATOR_BROKER_TIMEOUT`] rather than
    /// the 60 s default, so a pump that has stopped cannot hold an MCP handler
    /// thread for a minute; nothing a person sees is behind it.
    ///
    /// `investigator` is the ninth argument and not one of IN2 §3.3 rule 13's
    /// eight; see [`InvestigatorSessionContext`] and erratum D-R62.
    ///
    /// # Errors
    ///
    /// Returns an MCP server error when the listener, export worker, or server
    /// thread cannot start.
    #[allow(clippy::too_many_arguments)]
    pub fn start_investigator_session(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        exporter: Arc<dyn Export>,
        project_path: Arc<RwLock<Option<PathBuf>>>,
        incidents: IncidentLogHandle,
        capability_denylist: &'static [&'static str],
        worker_threads: usize,
        investigator: InvestigatorSessionContext,
    ) -> Result<Self, McpServerError> {
        Self::start_configured_for_investigator(
            core,
            playback,
            analysis,
            Some(exporter),
            ConfirmationBroker::for_incident(INVESTIGATOR_BROKER_TIMEOUT, investigator.incident),
            false,
            project_path,
            incidents,
            capability_denylist,
            Some(worker_threads),
            Some(investigator),
            None,
        )
    }

    fn start_with_broker(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        confirmations: ConfirmationBroker,
    ) -> Result<Self, McpServerError> {
        Self::start_configured(
            core,
            playback,
            analysis,
            None,
            confirmations,
            true,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
            &[],
            None,
        )
    }

    /// Two more arguments than clippy's default: the eighth is the session's
    /// incident log (IN1 §5.1 rule 3) and the ninth and tenth are the
    /// investigator's capability denylist and its Tokio worker count
    /// (IN2 §3.3 rule 13). Every public constructor above still takes at most
    /// six, defaults the denylist to `&[]` and leaves the worker count at
    /// Tokio's own — the rule IN1 already stated for the incident handle,
    /// extended by two rather than reopened.
    #[allow(clippy::too_many_arguments)]
    fn start_configured(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        exporter: Option<Arc<dyn Export>>,
        confirmations: ConfirmationBroker,
        publish_to_playback: bool,
        project_path: Arc<RwLock<Option<PathBuf>>>,
        incidents: IncidentLogHandle,
        capability_denylist: &'static [&'static str],
        worker_threads: Option<usize>,
    ) -> Result<Self, McpServerError> {
        Self::start_configured_for_investigator(
            core,
            playback,
            analysis,
            exporter,
            confirmations,
            publish_to_playback,
            project_path,
            incidents,
            capability_denylist,
            worker_threads,
            None,
            None,
        )
    }

    /// [`Self::start_configured`] with the one field only an investigator
    /// server has.
    ///
    /// Eleven arguments: [`Self::start_configured`]'s ten plus
    /// `investigator`. It is private and has exactly two callers — the public
    /// `start_configured` passing `None`, and `start_investigator_session`
    /// passing `Some` — so the thing a reader needs to see is which of the two
    /// differs, which a struct would hide (IN2 §0.4 o's argument, one level
    /// down).
    #[allow(clippy::too_many_arguments)]
    fn start_configured_for_investigator(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        exporter: Option<Arc<dyn Export>>,
        confirmations: ConfirmationBroker,
        publish_to_playback: bool,
        project_path: Arc<RwLock<Option<PathBuf>>>,
        incidents: IncidentLogHandle,
        capability_denylist: &'static [&'static str],
        worker_threads: Option<usize>,
        investigator: Option<InvestigatorSessionContext>,
        shared_exports: Option<ExportQueue>,
    ) -> Result<Self, McpServerError> {
        let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .map_err(McpServerError::Bind)?;
        let address = listener.local_addr().map_err(McpServerError::Listener)?;
        listener
            .set_nonblocking(true)
            .map_err(McpServerError::Listener)?;
        let endpoint = format!("http://{address}/mcp");
        let (shutdown, shutdown_rx) = oneshot::channel();
        let export_queue = shared_exports.or(exporter
            .map(|exporter| {
                ExportQueue::with_lut_project_path(
                    exporter,
                    Arc::clone(&analysis),
                    Arc::clone(&project_path),
                )
            })
            .transpose()?);
        let tool_surface_metrics = ToolSurfaceMetrics::measure(&KinewrightMcp::served_tools()?);
        let served_tool_allowlist = if investigator.is_some() {
            Some(&crate::runtime::INVESTIGATOR_TOOL_NAMES as &'static [&'static str])
        } else {
            None
        };
        let handler = KinewrightMcp::configured(
            core,
            playback,
            analysis,
            export_queue.clone(),
            confirmations.clone(),
            publish_to_playback,
            Arc::clone(&project_path),
            Arc::clone(&incidents),
        )
        .with_capability_denylist(capability_denylist)
        .with_investigator_context(investigator)
        .with_served_tool_allowlist(served_tool_allowlist);
        let dialogue_measurements = Arc::clone(&handler.dialogue_measurements);
        let result_sizes = Arc::clone(&handler.result_sizes);
        #[cfg(feature = "eval-harness")]
        let ja_request_counts = Arc::clone(&handler.ja_request_counts);
        let server_thread = thread::Builder::new()
            .name("kinewright-mcp".to_owned())
            .spawn(move || run_server(listener, handler, shutdown_rx, worker_threads, None))
            .map_err(McpServerError::Thread)?;
        Ok(Self {
            dialogue_measurements,
            result_sizes,
            #[cfg(feature = "eval-harness")]
            ja_request_counts,
            endpoint,
            confirmations,
            project_path,
            incidents,
            tool_surface_metrics,
            export_queue,
            shutdown: Some(shutdown),
            thread: Some(server_thread),
        })
    }

    /// Install the content/stream-bound cache service shared by this endpoint's
    /// handlers. Visibility still depends on `SERVE_DIALOGUE_TOOLS`.
    /// # Errors
    /// Refuses a poisoned service slot.
    pub fn install_dialogue_measurements(
        &self,
        provider: Arc<dyn crate::dialogue_tools::DialogueMeasurements>,
    ) -> Result<(), String> {
        *self
            .dialogue_measurements
            .write()
            .map_err(|_| "dialogue measurement slot poisoned")? = Some(provider);
        Ok(())
    }

    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Actual loopback tool-handler ingress/completion counts, eval only.
    #[cfg(feature = "eval-harness")]
    #[must_use]
    pub fn ja_request_counts(&self) -> [u64; 2] {
        self.ja_request_counts
            .each_ref()
            .map(|n| n.load(std::sync::atomic::Ordering::Relaxed))
    }

    #[must_use]
    pub fn confirmations(&self) -> ConfirmationBroker {
        self.confirmations.clone()
    }

    /// The shared saved-project-path handle backing the CC4 LUT store.
    ///
    /// The owner of the project session publishes the saved project file path
    /// here; the store root is derived from it as
    /// `<dir>/<stem>.kinewright-assets` on every use and never persisted
    /// (CC4 §2.2). Until a path is published, `import_lut_asset` reports
    /// `project_not_saved` and every availability surface reports
    /// `unknown_no_store` rather than inventing a status.
    #[must_use]
    pub fn project_path_handle(&self) -> Arc<RwLock<Option<PathBuf>>> {
        Arc::clone(&self.project_path)
    }

    /// The shared [`IncidentLog`] this server answers `get_incidents` from.
    ///
    /// `get_incidents` reads this log and never re-classifies the document's
    /// assets, which is what stops it reporting a white-point incident for
    /// every correctly tagged source (IN1 §6.5 rule 24).
    #[must_use]
    pub fn incident_log_handle(&self) -> IncidentLogHandle {
        Arc::clone(&self.incidents)
    }

    /// Publish (or clear) the saved project file path for this session.
    pub fn set_project_path(&self, path: Option<PathBuf>) {
        if let Ok(mut slot) = self.project_path.write() {
            *slot = path;
        }
    }

    #[must_use]
    pub fn result_sizes(&self) -> crate::runtime::ResultSizeMetrics {
        let mut result = self.result_sizes.lock().map_or_else(
            |_| crate::runtime::ResultSizeMetrics {
                incomplete: true,
                ..Default::default()
            },
            |v| v.clone(),
        );
        result.incomplete |= result.requests != result.count;
        result
    }

    #[must_use]
    pub const fn tool_surface_metrics(&self) -> ToolSurfaceMetrics {
        self.tool_surface_metrics
    }

    /// Use the project's queue so endpoint retirement cannot cancel accepted exports.
    ///
    /// # Errors
    /// Returns an MCP server error if the listener or server thread cannot start.
    pub fn start_isolated_with_export_queue(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        queue: ExportQueue,
        project_path: Arc<RwLock<Option<PathBuf>>>,
        incidents: IncidentLogHandle,
    ) -> Result<Self, McpServerError> {
        Self::start_configured_for_investigator(
            core,
            playback,
            analysis,
            None,
            ConfirmationBroker::default(),
            false,
            project_path,
            incidents,
            &[],
            None,
            None,
            Some(queue),
        )
    }

    #[must_use]
    pub fn export_queue(&self) -> Option<ExportQueue> {
        self.export_queue.clone()
    }

    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.thread
            .as_ref()
            .is_none_or(thread::JoinHandle::is_finished)
    }

    /// Stop the server and join its thread.
    ///
    /// **Close every client of this endpoint first** (erratum D-R67). `axum`'s
    /// graceful shutdown waits for live connections, and a streamable-HTTP MCP
    /// client holds one open for as long as it is connected — measured at
    /// **300 s** against an un-closed [`crate::ScriptedSession`] before this
    /// slice bounded it. The wait is now capped at
    /// [`GRACEFUL_SHUTDOWN_TIMEOUT`], so the network grace period is two seconds and one
    /// connection may be abandoned mid-flight. Owned blocking native calls
    /// still have to finish before their runtime is released.
    ///
    /// The designed order, which the application must keep (IN2 §3.7 rule 37):
    /// `pump_session` returns → it has already called
    /// `AgentSession::interrupt`, which closes the scripted session's own MCP
    /// client → the session is dropped → **then** the branch's `McpServer` is
    /// shut down. [`Drop`] follows the same ordering. The network grace period
    /// is bounded, but owned native calls must finish before their runtime exits.
    pub fn shutdown(mut self) {
        self.request_shutdown();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }

    /// Reject confirmations and signal shutdown without joining. The owner must
    /// retain this server until `shutdown` or Drop can join it off the UI path.
    pub fn request_shutdown(&mut self) {
        self.confirmations
            .reject_all("the Kinewright agent session was interrupted");
        if let Some(shutdown) = self.shutdown.take() {
            crate::writer_host::unregister_mcp(&self.endpoint);
            let _ = shutdown.send(());
        }
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        self.request_shutdown();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run_server(
    listener: TcpListener,
    handler: KinewrightMcp,
    shutdown: oneshot::Receiver<()>,
    worker_threads: Option<usize>,
    host_auth: Option<crate::writer_host::HostBootstrap>,
) {
    // IN2 §3.3 rule 13 bounded only the investigator's runtime; every other
    // server took `new_multi_thread`'s default of one worker per CPU. The
    // default is now the bounded [`DEFAULT_WORKER_THREADS`], and an explicit
    // override (the investigator's [`INVESTIGATOR_WORKER_THREADS`]) still
    // wins. Blocking work never sat on these workers: `tools/call` runs on
    // the blocking pool and the export queue owns its own thread.
    let runtime = build_server_runtime(worker_threads);
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(listener)
            .expect("validated MCP listener must enter Tokio");
        let service: StreamableHttpService<KinewrightMcp, LocalSessionManager> =
            StreamableHttpService::new(
                move || Ok(handler.clone()),
                Arc::default(),
                StreamableHttpServerConfig::default(),
            );
        let router = axum::Router::new().nest_service("/mcp", service);
        let router = if let Some(auth) = host_auth {
            router.layer(axum::middleware::from_fn_with_state(
                auth,
                crate::writer_host::guard_mcp,
            ))
        } else {
            router
        };
        // Erratum D-R67: `with_graceful_shutdown` begins draining when its
        // future resolves and then waits for every live connection to close on
        // its own — measured at 300 s against a streamable-HTTP MCP client
        // nobody closed. Delaying the drain does not bound it; **racing** it
        // does. `drained` fires at the same moment the drain begins, and the
        // arm below abandons the serve future `GRACEFUL_SHUTDOWN_TIMEOUT`
        // later. The runtime is dropped immediately after this block, so an
        // abandoned connection is torn down rather than leaked.
        let (drain_started, drain_begun) = oneshot::channel::<()>();
        let serve = axum::serve(listener, router).with_graceful_shutdown(async move {
            let _ = shutdown.await;
            let _ = drain_started.send(());
        });
        tokio::select! {
            () = async { let _ = serve.await; } => {}
            () = async move {
                if drain_begun.await.is_ok() {
                    tokio::time::sleep(GRACEFUL_SHUTDOWN_TIMEOUT).await;
                } else {
                    // The drain never began, which means the serve future is
                    // finishing on its own; let the other arm win.
                    std::future::pending::<()>().await;
                }
            } => {}
        }
    });
}

/// Only the host's dispatched command kind can classify receipt/status data.
/// Evidence pages provide an additional boundary, independent of these guards.
#[derive(Clone, Copy)]
enum TaskReplyKind {
    Plain,
    Command,
    Publication,
    Completion,
}
struct TaskReplyMetadata {
    receipt: Option<serde_json::Value>,
    publication_status: Option<serde_json::Value>,
    completion_status: Option<serde_json::Value>,
}
impl TaskReplyKind {
    fn for_tool(name: &str) -> Self {
        match name {
            "publish_result" => Self::Publication,
            "finish_task" => Self::Completion,
            _ if crate::writer_host::task_mcp::is_capability(name) => Self::Command,
            _ => Self::Plain,
        }
    }
    fn take_metadata(self, outcome: &mut serde_json::Value, failed: bool) -> TaskReplyMetadata {
        let has_receipt = !matches!(self, Self::Plain);
        let is_publication = matches!(self, Self::Publication);
        let is_completion = matches!(self, Self::Completion);
        let receipt = if has_receipt && !failed {
            outcome.get("receipt").cloned()
        } else {
            None
        };
        let publication_status = if is_publication && !failed {
            outcome
                .as_object_mut()
                .and_then(|value| value.remove("publication_status"))
        } else {
            None
        };
        let completion_status = if is_completion && !failed {
            outcome
                .as_object_mut()
                .and_then(|value| value.remove("completion_status"))
        } else {
            None
        };
        TaskReplyMetadata {
            receipt,
            publication_status,
            completion_status,
        }
    }
}

#[cfg(test)]
mod task_reply_metadata_tests {
    #[test]
    fn te12_typed_command_controls_reply_metadata() {
        let data = serde_json::json!({"receipt":{"decision":{"kind":"applied"}},"controls":{"owner_epoch":0},"publication_status":{"already_published":true},"completion_status":{"state":"complete"},"kept":"opaque result data"});
        for (tool, receipt, publication, completion) in [
            ("read_task_evidence", false, false, false),
            ("read_task_result", false, false, false),
            ("read_child_result", false, false, false),
            ("get_timeline_state", false, false, false),
            ("commit_edit_plan", false, false, false),
            ("freeze_task", true, false, false),
            ("publish_result", true, true, false),
            ("finish_task", true, false, true),
        ] {
            for failed in [false, true] {
                let mut outcome = data.clone();
                let metadata =
                    super::TaskReplyKind::for_tool(tool).take_metadata(&mut outcome, failed);
                let mut expected = data.clone();
                if publication && !failed {
                    expected
                        .as_object_mut()
                        .unwrap()
                        .remove("publication_status");
                }
                if completion && !failed {
                    expected
                        .as_object_mut()
                        .unwrap()
                        .remove("completion_status");
                }
                assert_eq!(
                    outcome, expected,
                    "TE12_EVIDENCE_UNMODIFIED {tool} failed={failed}"
                );
                assert_eq!(
                    metadata.receipt,
                    (receipt && !failed).then(|| data["receipt"].clone()),
                    "TE12_TYPED_RECEIPT {tool}"
                );
                assert_eq!(
                    metadata.publication_status,
                    (publication && !failed).then(|| data["publication_status"].clone()),
                    "TE12_TYPED_PUBLICATION {tool}"
                );
                assert_eq!(
                    metadata.completion_status,
                    (completion && !failed).then(|| data["completion_status"].clone()),
                    "TE12_TYPED_COMPLETION {tool}"
                );
            }
        }
    }
}

fn host_scoped_tool_admitted(request: &CallToolRequestParams) -> bool {
    fn paths_or_owned_inputs(value: &serde_json::Value) -> bool {
        match value {
            serde_json::Value::Object(fields) => fields.iter().any(|(key, value)| {
                let key = key.to_ascii_lowercase();
                key.contains("path")
                    || key.contains("asset")
                    || key.contains("lut")
                    || key.contains("export")
                    || key.contains("relink")
                    || paths_or_owned_inputs(value)
            }),
            serde_json::Value::Array(values) => values.iter().any(paths_or_owned_inputs),
            serde_json::Value::String(s) => {
                let s = s.to_ascii_lowercase();
                s.contains("import")
                    || s.contains("relink")
                    || s.contains("lut")
                    || s.contains("asset")
                    || s.contains("export")
            }
            _ => false,
        }
    }
    match request.name.as_ref() {
        "get_timeline_state"
        | "search_capabilities"
        | "get_capability"
        | "discard_edit_plan"
        | "commit_edit_plan" => true,
        "invoke_capability" => {
            matches!(
                request
                    .arguments
                    .as_ref()
                    .and_then(|a| a.get("name"))
                    .and_then(serde_json::Value::as_str),
                Some("get_timeline_state" | "get_import_report" | "inspect_interchange")
            )
        }
        "prepare_edit_plan" => !request
            .arguments
            .as_ref()
            .is_some_and(|a| paths_or_owned_inputs(&serde_json::Value::Object(a.clone()))),
        _ => false,
    }
}

#[derive(Clone)]
struct KinewrightMcp {
    dialogue_measurements: crate::dialogue_tools::ProviderSlot,
    // Handler clones address the same Core; they share its proven-prefix cache.
    result_sizes: Arc<Mutex<crate::runtime::ResultSizeMetrics>>,
    #[cfg(feature = "eval-harness")]
    ja_request_counts: Arc<[std::sync::atomic::AtomicU64; 2]>,
    core: Core,
    playback: Arc<dyn Playback>,
    analysis: Arc<dyn Analysis>,
    export_queue: Option<ExportQueue>,
    confirmations: ConfirmationBroker,
    publish_to_playback: bool,
    prepared_plans: Arc<Mutex<PreparedPlanStore>>,
    /// See [`McpServer::project_path_handle`].
    project_path: Arc<RwLock<Option<PathBuf>>>,
    /// See [`McpServer::incident_log_handle`].
    incidents: IncidentLogHandle,
    /// See [`INVESTIGATOR_CAPABILITY_DENYLIST`]. Empty for every server but an
    /// investigator's, which is what leaves every other server byte-for-byte
    /// unchanged (IN2 §6 rule 2).
    capability_denylist: &'static [&'static str],
    /// See [`InvestigatorSessionContext`]. `None` for every server but an
    /// investigator's, and `propose_fix` refuses without it.
    investigator: Option<InvestigatorSessionContext>,
    /// Per-instance served-tool allowlist (H0, lead ruling §8.1b). `None`
    /// serves the static [`Self::served_tools`] surface; the investigator
    /// constructor sets `Some(&INVESTIGATOR_TOOL_NAMES)` so its `list_tools`
    /// serves exactly the six session tools. Every other constructor leaves
    /// `None`, which is what leaves every other server byte-for-byte
    /// unchanged.
    served_tool_allowlist: Option<&'static [&'static str]>,
    host_scoped: bool,
    task_endpoint: Option<crate::orchestration::tasks::TaskEndpoint>,
    task_control: Option<crate::writer_host::task_mcp::TaskMcp>,
    #[cfg(test)]
    task_admission_hook: Option<Arc<dyn Fn() + Send + Sync>>,
}

impl KinewrightMcp {
    fn check_batch_history(&self, operations: &[Operation]) -> Result<(), String> {
        if let Some(endpoint) = &self.task_endpoint {
            endpoint.check_batch_history(&self.core, operations)
        } else {
            // The executor refuses atomically under its creation bounds.
            Ok(())
        }
    }
    #[cfg(test)]
    fn new(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        confirmations: ConfirmationBroker,
    ) -> Self {
        Self::configured(
            core,
            playback,
            analysis,
            None,
            confirmations,
            true,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
        )
    }

    /// One more argument than clippy's default, for the reason
    /// [`McpServer::start_configured`] carries.
    #[allow(clippy::too_many_arguments)]
    fn configured(
        core: Core,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        export_queue: Option<ExportQueue>,
        confirmations: ConfirmationBroker,
        publish_to_playback: bool,
        project_path: Arc<RwLock<Option<PathBuf>>>,
        incidents: IncidentLogHandle,
    ) -> Self {
        Self {
            dialogue_measurements: Arc::default(),
            core,
            result_sizes: Arc::default(),
            #[cfg(feature = "eval-harness")]
            ja_request_counts: Arc::new(std::array::from_fn(|_| {
                std::sync::atomic::AtomicU64::new(0)
            })),
            playback,
            analysis,
            export_queue,
            confirmations,
            publish_to_playback,
            prepared_plans: Arc::new(Mutex::new(PreparedPlanStore::default())),
            project_path,
            incidents,
            capability_denylist: &[],
            investigator: None,
            served_tool_allowlist: None,
            host_scoped: false,
            task_endpoint: None,
            task_control: None,
            #[cfg(test)]
            task_admission_hook: None,
        }
    }

    /// H3 supplies an endpoint narrowed from the current resolved Producer.
    #[allow(dead_code, reason = "H3 owns the production scoped-server constructor")]
    fn with_task_endpoint(mut self, endpoint: crate::orchestration::tasks::TaskEndpoint) -> Self {
        self.task_endpoint = Some(endpoint);
        self
    }

    /// The same handler, refusing every capability in `denylist` through
    /// `invoke_capability`.
    ///
    /// A builder rather than a ninth constructor argument, so the nine
    /// existing `configured` call sites keep their shape and a server that
    /// does not ask for a denylist cannot accidentally be given one.
    fn with_capability_denylist(mut self, denylist: &'static [&'static str]) -> Self {
        self.capability_denylist = denylist;
        self
    }

    /// The same handler, answering `propose_fix` for one incident.
    fn with_investigator_context(
        mut self,
        investigator: Option<InvestigatorSessionContext>,
    ) -> Self {
        self.investigator = investigator;
        self
    }

    /// The same handler, serving only `allowlist` from `list_tools`.
    ///
    /// A builder beside `with_capability_denylist`, so the nine existing
    /// `configured` call sites keep their shape and a server that does not
    /// ask for an allowlist cannot accidentally be given one.
    fn with_served_tool_allowlist(mut self, allowlist: Option<&'static [&'static str]>) -> Self {
        self.served_tool_allowlist = allowlist;
        self
    }

    fn capability_tools() -> Result<Vec<Tool>, SchemaError> {
        let mut tools = operation_tools()?
            .into_iter()
            .map(|definition| definition.tool)
            .collect::<Vec<_>>();
        tools.extend(inspector_tools());
        if crate::dialogue_tools::SERVE_DIALOGUE_TOOLS {
            tools.extend(dialogue_dispatch::tools());
        }
        Ok(tools)
    }

    /// The 7 served tools, built directly from the shared compact
    /// authority instead of by building the whole 141-tool registry and
    /// discarding all but [`crate::runtime::COMPACT_TOOL_NAMES`].
    ///
    /// Every `start` / `list_tools` / `get_tool` call used to pay for 54
    /// generated operation schemas plus 87 inspector schemas to serve 7
    /// tools. The descriptors are byte-for-byte the registry's — the same
    /// constructors feed `inspector_tools()`, pinned by
    /// `served_tools_equal_serialized_filtered_registry` — and the serving
    /// order is the filtered registry order, which is
    /// [`crate::runtime::COMPACT_TOOL_NAMES`] order. The `Result` stays so
    /// call sites keep their shape; the compact path builds no operation
    /// schema and cannot fail, while [`Self::capability_tools`] still
    /// surfaces [`SchemaError`] where the full registry is genuinely needed.
    #[allow(clippy::unnecessary_wraps)] // Preserve the existing schema-result interface.
    fn served_tools() -> Result<Vec<Tool>, SchemaError> {
        Ok(compact_tools_cached())
    }

    /// This instance's served tools: the static served surface, filtered
    /// through the per-instance allowlist when one is set (H0).
    fn served_tools_for_instance(&self) -> Result<Vec<Tool>, SchemaError> {
        let tools = if let Some(control) = &self.task_control {
            match control.role() {
                Ok(role) => task_role_tools(role)?,
                Err(_) => return Ok(Vec::new()),
            }
        } else {
            Self::served_tools()?
        };
        match self.served_tool_allowlist {
            Some(allowlist) => Ok(tools
                .into_iter()
                .filter(|tool| allowlist.contains(&tool.name.as_ref()))
                .collect()),
            None => Ok(tools),
        }
    }

    #[cfg(test)]
    fn tools() -> Result<Vec<Tool>, SchemaError> {
        Self::capability_tools()
    }

    fn call_exposed_blocking(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult, McpError> {
        let Some(control) = &self.task_control else {
            return self.call_exposed_inner(request);
        };
        // C5 fix 10: every refused product call of a task is counted by the
        // product's tool name and a fixed code; its text is never kept.
        let capability = request
            .arguments
            .as_ref()
            .and_then(|arguments| arguments.get("name"))
            .and_then(serde_json::Value::as_str);
        let tool = crate::writer_host::task_mcp::product_tool_name(&request.name, capability);
        let reply_kind = TaskReplyKind::for_tool(&request.name);
        let reply = self.call_exposed_inner(request);
        let code = match &reply {
            Ok(result) if result.is_error == Some(true) => {
                Some(crate::writer_host::task_mcp::refusal_code(
                    &result
                        .content
                        .iter()
                        .filter_map(|content| content.as_text().map(|text| text.text.as_str()))
                        .collect::<Vec<_>>()
                        .join(" "),
                ))
            }
            Ok(_) => None,
            Err(error) if error.code == rmcp::model::ErrorCode::INVALID_PARAMS => Some(
                kinewright_project::orchestration_accounting::ToolRefusalCode::InvalidArguments,
            ),
            Err(error) => Some(crate::writer_host::task_mcp::refusal_code(&error.message)),
        };
        if let Some(code) = code {
            control.record_refusal(tool, code);
        }
        // Preserve the operation's result even if live authorization/refresh
        // fails after a commit. Only the optional metadata may disappear.
        let (mut outcome, failed, original_content) = match reply {
            Ok(CallToolResult {
                content,
                structured_content,
                is_error,
                ..
            }) => {
                let failed = is_error == Some(true);
                let outcome = structured_content.unwrap_or_else(|| {
                    serde_json::json!({
                        "content": &content, "is_error": failed
                    })
                });
                (outcome, failed, Some(content))
            }
            Err(error) => (
                serde_json::json!({"error":error.message,"code":error.code}),
                true,
                None,
            ),
        };
        let TaskReplyMetadata {
            receipt,
            publication_status,
            completion_status,
        } = reply_kind.take_metadata(&mut outcome, failed);
        let mut value = control.reply(outcome, receipt);
        if let Some(status) = completion_status {
            value["completion_status"] = status;
        }
        if let Some(status) = publication_status {
            value["publication_status"] = status;
        }
        let mut result = success_structured("task reply", value);
        result.is_error = Some(failed);
        if let Some(content) = original_content {
            result.content = content;
        }
        Ok(result)
    }

    #[allow(
        clippy::too_many_lines,
        reason = "keep role, liveness, root and served-name gates at one dispatch boundary"
    )]
    fn call_exposed_inner(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResult, McpError> {
        // Preserve the unrelated compact endpoint's existing refusal contract.
        if self.task_control.is_none() && request.name == "invoke_capability" {
            let args: InvokeCapabilityArgs = decode_args(
                "invoke_capability",
                request.arguments.clone().unwrap_or_default(),
            )?;
            if crate::writer_host::task_mcp::is_capability(&args.name) {
                return Ok(error_text("task_scope: no task control attachment"));
            }
        }
        if let Some(control) = &self.task_control {
            if request.name == "finish_task"
                && let Some(result) = control.retry_pending_completion(serde_json::Value::Object(
                    request.arguments.clone().unwrap_or_default(),
                ))
            {
                return Ok(match result {
                    Ok(result) => success_structured("task outcome", result),
                    Err(error) => error_text(error.to_string()),
                });
            }
            let role = match control.role() {
                Ok(role) => role,
                Err(error) => {
                    return Ok(error_text(task_edit_error(
                        &request.name,
                        &error.to_string(),
                    )));
                }
            };
            if request
                .arguments
                .as_ref()
                .is_some_and(|arguments| arguments.contains_key("role"))
            {
                return Ok(error_text("task_scope: caller role is not authority"));
            }
            if !crate::writer_host::task_mcp::manifest::names(role).contains(&request.name.as_ref())
            {
                return Ok(error_text("task_scope: tool hidden for durable task role"));
            }
            if crate::writer_host::task_mcp::is_capability(&request.name)
                || matches!(
                    request.name.as_ref(),
                    "read_task_result"
                        | "read_task_evidence"
                        | "read_child_result"
                        | "read_review_stills"
                        | "get_timeline_state"
                )
            {
                return Ok(
                    match control.call(
                        &request.name,
                        serde_json::Value::Object(request.arguments.unwrap_or_default()),
                    ) {
                        Ok(crate::writer_host::task_mcp::TaskMcpReply::Json(result)) => {
                            success_structured("task outcome", result)
                        }
                        Ok(crate::writer_host::task_mcp::TaskMcpReply::WithImages {
                            summary,
                            structured,
                            images,
                        }) => {
                            let mut blocks = Vec::with_capacity(1 + images.len());
                            blocks.push(ContentBlock::text(summary));
                            for image in images {
                                blocks.push(ContentBlock::image(
                                    BASE64.encode(image.bytes),
                                    image.mime_type,
                                ));
                            }
                            let mut result = CallToolResult::success(blocks);
                            result.structured_content = Some(structured);
                            result
                        }
                        Err(error) => error_text(error.to_string()),
                    },
                );
            }
        }
        let _task_admission = if let Some(endpoint) = &self.task_endpoint {
            if !endpoint.matches_core(&self.core) {
                return Ok(error_text("task_scope: endpoint/Core identity mismatch"));
            }
            match endpoint.admit() {
                Ok(guard) => Some(guard),
                Err(error) => {
                    return Ok(error_text(if self.task_control.is_some() {
                        task_edit_error(&request.name, &error)
                    } else {
                        error
                    }));
                }
            }
        } else {
            None
        };
        #[cfg(test)]
        if let Some(hook) = &self.task_admission_hook {
            hook();
        }
        if self.host_scoped
            && !(host_scoped_tool_admitted(&request)
                || self.dialogue_enabled() && dialogue_dispatch::host_admitted(&request))
        {
            return Ok(error_text(
                "root_refused: this file/media operation requires an identity-pinned input/output capability; forwarded path strings alone do not authorize filesystem IO",
            ));
        }
        if !(crate::runtime::COMPACT_TOOL_NAMES.contains(&request.name.as_ref())
            || self.task_control.is_some()
                && self.dialogue_enabled()
                && matches!(
                    request.name.as_ref(),
                    "get_timeline_transcript" | "cut_dialogue" | "check_dialogue_cut"
                ))
        {
            return Ok(error_text(format!(
                "{} is an internal capability, not an MCP tool; use search_capabilities, get_capability, and invoke_capability or prepare_edit_plan",
                request.name
            )));
        }
        self.call_blocking(request)
    }

    #[allow(clippy::too_many_lines)]
    fn call_blocking(&self, request: CallToolRequestParams) -> Result<CallToolResult, McpError> {
        if let Some(endpoint) = &self.task_endpoint
            && let Err(error) = endpoint.admit_capability(request.name.as_ref())
        {
            return Ok(error_text(error));
        }
        let arguments = request.arguments.unwrap_or_default();
        match request.name.as_ref() {
            "cut_dialogue" if self.dialogue_enabled() => {
                self.cut_dialogue(&decode_args("cut_dialogue", arguments)?)
            }
            "check_dialogue_cut" if self.dialogue_enabled() => {
                self.check_dialogue(&decode_args("check_dialogue_cut", arguments)?)
            }
            "search_capabilities" => {
                let args: CapabilitySearchArgs = decode_args("search_capabilities", arguments)?;
                let mut tools = self
                    .dialogue_catalog()
                    .map_err(|error| McpError::internal_error(error.to_string(), None))?;
                if self.task_control.is_some() {
                    tools.extend(task_control_tools());
                }
                let found = search_capability_queries(&tools, &args);
                Ok(success_structured(
                    format!("found {} matching Kinewright capabilities", found.len()),
                    serde_json::json!({
                        "capabilities": found,
                        "next": "Call get_capability once with the exact names needed before invoking them or using edit operations in prepare_edit_plan."
                    }),
                ))
            }
            "get_capability" => {
                let args: CapabilityArgs = decode_args("get_capability", arguments)?;
                let mut tools = self
                    .dialogue_catalog()
                    .map_err(|error| McpError::internal_error(error.to_string(), None))?;
                if self.task_control.is_some() {
                    tools.extend(task_control_tools());
                }
                Ok(open_capabilities(&tools, args))
            }
            "invoke_capability" => {
                let args: InvokeCapabilityArgs = decode_args("invoke_capability", arguments)?;
                if !(is_invocable_capability(&args.name)
                    || self.dialogue_enabled()
                        && crate::dialogue_tools::TOOL_NAMES.contains(&args.name.as_str()))
                {
                    return Ok(error_text(format!(
                        "capability {} cannot be invoked through the compact dispatcher; edit operations must be prepared and committed atomically",
                        args.name
                    )));
                }
                // IN2 §6 rule 2: the one chokepoint that exists. The CLI
                // allowlist is the harness's; this is the server's, and it is
                // what stops a session cancelling the person's running export.
                if self.capability_denylist.contains(&args.name.as_str()) {
                    return Ok(error_text(format!(
                        "capability {} is not available to an investigator session: its effect lands outside this session's branch document",
                        args.name
                    )));
                }
                let serde_json::Value::Object(arguments) = args.arguments else {
                    return Ok(error_text("capability arguments must be a JSON object"));
                };
                self.call_blocking(CallToolRequestParams::new(args.name).with_arguments(arguments))
            }
            "prepare_edit_plan" => {
                let args: PrepareEditPlanArgs = decode_args("prepare_edit_plan", arguments)?;
                let (actual_revision, document) = self.snapshot()?;
                let plan: Result<PreparedEditPlan, String> = if args.expected_revision
                    == actual_revision
                {
                    match decode_plan_operations(args.operations) {
                        Ok(operations) => {
                            self.prepare_operations(args.expected_revision, &document, operations)
                        }
                        Err(error) => Err(error.to_string()),
                    }
                } else {
                    Err(format!(
                        "timeline revision conflict: expected {}, actual {}",
                        args.expected_revision, actual_revision
                    ))
                };
                Ok(match plan {
                    Ok(plan) => success_structured(
                        format!(
                            "prepared edit plan {}; review its preview, then commit it at timeline revision {}",
                            plan.id, plan.expected_revision
                        ),
                        serde_json::json!({
                            "plan_id": plan.id,
                            "preview": plan.preview,
                        }),
                    ),
                    Err(error) => error_text(error),
                })
            }
            "commit_edit_plan" => {
                let args: CommitEditPlanArgs = decode_args("commit_edit_plan", arguments)?;
                let plan = {
                    let plans = self.prepared_plans.lock().map_err(|_| {
                        McpError::internal_error("prepared plan store stopped", None)
                    })?;
                    let Some(plan) = plans.get(args.plan_id) else {
                        return Ok(error_text(format!(
                            "prepared edit plan {} is missing or expired; prepare it again against the current timeline revision",
                            args.plan_id
                        )));
                    };
                    if args.expected_revision != plan.expected_revision {
                        return Ok(error_text(format!(
                            "prepared edit plan {} belongs to timeline revision {}, not {}",
                            args.plan_id, plan.expected_revision, args.expected_revision
                        )));
                    }
                    plan
                };
                let (commit_revision, commit_document) = self.snapshot()?;
                if args.expected_revision != commit_revision {
                    return Ok(revision_conflict_text(
                        args.expected_revision,
                        commit_revision,
                    ));
                }
                if let Err(error) = self
                    .ensure_verified_source_assets(&commit_document, &plan.referenced_source_assets)
                {
                    return Ok(error_text(error));
                }
                let result = self.apply_edit_plan(args.expected_revision, &plan.operations)?;
                if result.is_error != Some(true) {
                    self.prepared_plans
                        .lock()
                        .map_err(|_| McpError::internal_error("prepared plan store stopped", None))?
                        .take(args.plan_id);
                }
                Ok(result)
            }
            "discard_edit_plan" => {
                let args: DiscardEditPlanArgs = decode_args("discard_edit_plan", arguments)?;
                let discarded = self
                    .prepared_plans
                    .lock()
                    .map_err(|_| McpError::internal_error("prepared plan store stopped", None))?
                    .discard(args.plan_id);
                Ok(if discarded {
                    success_text(format!("discarded prepared edit plan {}", args.plan_id))
                } else {
                    error_text(format!(
                        "prepared edit plan {} is missing or expired",
                        args.plan_id
                    ))
                })
            }
            // IN1 §6.1 rule 1: both are reached only through
            // `invoke_capability`, which re-enters this dispatcher by name.
            "get_incidents" => {
                let args: GetIncidentsArgs = decode_args("get_incidents", arguments)?;
                self.get_incidents(&args)
            }
            "resolve_incident" => {
                let args: ResolveIncidentArgs = decode_args("resolve_incident", arguments)?;
                self.resolve_incident(&args)
            }
            // IN2 §4.1 rule 2: the third registry-only incident capability,
            // reached only through `invoke_capability`.
            "propose_fix" => {
                let args: ProposeFixArgs = decode_args("propose_fix", arguments)?;
                self.propose_fix(&args)
            }
            "inspect_interchange" => {
                if self.host_scoped {
                    return Ok(interchange::outside_roots());
                }
                Ok(interchange::inspect_timeline(decode_args(
                    "inspect_interchange",
                    arguments,
                )?))
            }
            "get_import_report" => {
                let args = decode_args("get_import_report", arguments)?;
                let (revision, document) = self.snapshot()?;
                Ok(interchange::import_report(
                    &args,
                    revision,
                    &document.imported_from,
                ))
            }
            "get_timeline_state" => {
                let (revision, document) = self.snapshot()?;
                Ok(success_text(format!(
                    "timeline_revision={revision}\n{}",
                    render_timeline_state(&document)
                )))
            }
            "get_color_context" => {
                let args: ColorContextArgs = decode_args("get_color_context", arguments)?;
                self.color_context(&args)
            }
            "plan_primary_correction" => {
                let args: PrimaryCorrectionPlanArgs =
                    decode_args("plan_primary_correction", arguments)?;
                self.primary_correction_plan(&args)
            }
            "plan_color_wheels" => {
                let args: ColorWheelsPlanArgs = decode_args("plan_color_wheels", arguments)?;
                self.color_node_plan("plan_color_wheels", |document, revision| {
                    plan_color_wheels(document, revision, &args)
                })
            }
            "plan_color_curves" => {
                let args: ColorCurvesPlanArgs = decode_args("plan_color_curves", arguments)?;
                self.color_node_plan("plan_color_curves", |document, revision| {
                    plan_color_curves(document, revision, &args)
                })
            }
            "plan_technical_lut" => {
                let args: LutNodePlanArgs = decode_args("plan_technical_lut", arguments)?;
                let (_, document) = self.snapshot()?;
                let looks = self.look_context(&document);
                self.color_node_plan("plan_technical_lut", |document, revision| {
                    plan_technical_lut(document, revision, &args, &looks)
                })
            }
            "plan_creative_look" => {
                let args: LutNodePlanArgs = decode_args("plan_creative_look", arguments)?;
                let (_, document) = self.snapshot()?;
                let looks = self.look_context(&document);
                self.color_node_plan("plan_creative_look", |document, revision| {
                    plan_creative_look(document, revision, &args, &looks)
                })
            }
            "plan_secondary_correction" => {
                let args: SecondaryCorrectionPlanArgs =
                    decode_args("plan_secondary_correction", arguments)?;
                self.color_node_plan("plan_secondary_correction", |document, revision| {
                    plan_secondary_correction(document, revision, self.analysis.as_ref(), &args)
                })
            }
            "inspect_grade_matte" => {
                let args: InspectGradeMatteArgs = decode_args("inspect_grade_matte", arguments)?;
                self.inspect_grade_matte(&args)
            }
            "track_matte_window" => {
                let args: TrackMatteWindowArgs = decode_args("track_matte_window", arguments)?;
                self.track_matte_window(&args)
            }
            "list_look_assets" => self.list_look_assets(),
            "import_lut_asset" => {
                let args: ImportLutAssetArgs = decode_args("import_lut_asset", arguments)?;
                self.import_lut_asset(&args)
            }
            "convert_legacy_look" => {
                let args: ConvertLegacyLookArgs = decode_args("convert_legacy_look", arguments)?;
                self.convert_legacy_look(&args)
            }
            "render_color_proof" => {
                let args: RenderColorProofArgs = decode_args("render_color_proof", arguments)?;
                self.render_color_proof(&args)
            }
            "get_media_status" => self.media_status(),
            "get_cache_status" => self.cache_status(),
            "clear_media_cache" => {
                let args: ClearMediaCacheArgs = decode_args("clear_media_cache", arguments)?;
                self.clear_media_cache(args.family)
            }
            "get_clip_info" => {
                let args: ClipInfoArgs = decode_args("get_clip_info", arguments)?;
                let document = self.document()?;
                Ok(match render_clip_info(&document, args.clip_id) {
                    Ok(rendered) => success_text(rendered),
                    Err(error) => error_text(error),
                })
            }
            "plan_source_program_edit" => {
                let args: SourceProgramEditArgs =
                    decode_args("plan_source_program_edit", arguments)?;
                self.source_program_edit_plan(&args)
            }
            "get_source_info" => {
                let args: SourceInfoArgs = decode_args("get_source_info", arguments)?;
                self.source_info(&args)
            }
            "get_source_storyboard" => {
                let args: SourceStoryboardArgs = decode_args("get_source_storyboard", arguments)?;
                self.source_storyboard(&args)
            }
            "get_source_shot_board" => {
                let args: SourceShotBoardArgs = decode_args("get_source_shot_board", arguments)?;
                self.source_shot_board(&args)
            }
            "get_cut_neighborhoods" => {
                let args: CutNeighborhoodsArgs = decode_args("get_cut_neighborhoods", arguments)?;
                self.cut_neighborhoods(&args)
            }
            "search_media" => {
                let args: MediaSearchArgs = decode_args("search_media", arguments)?;
                self.search_media(&args)
            }
            "get_frame_at" => {
                let args: FrameAtArgs = decode_args("get_frame_at", arguments)?;
                self.frame_at(args.timecode)
            }
            "get_video_scopes" => {
                let args: VideoScopesArgs = decode_args("get_video_scopes", arguments)?;
                self.video_scopes(&args)
            }
            "get_video_scopes_v2" => {
                let args: VideoScopesV2Args = decode_args("get_video_scopes_v2", arguments)?;
                self.video_scopes_v2(&args)
            }
            "analyze_color_shot" => {
                let args: AnalyzeColorShotArgs = decode_args("analyze_color_shot", arguments)?;
                self.analyze_color_shot(&args)
            }
            "get_color_qc" => {
                let args: ColorQcArgs = decode_args("get_color_qc", arguments)?;
                self.color_qc(&args)
            }
            "get_audio_qc" => {
                let args: AudioQcArgs = decode_args("get_audio_qc", arguments)?;
                self.audio_qc(&args)
            }
            "get_audio_repair" => {
                let args: AudioRepairArgs = decode_args("get_audio_repair", arguments)?;
                self.audio_repair(&args)
            }
            "plan_shot_match" => {
                let args: PlanShotMatchArgs = decode_args("plan_shot_match", arguments)?;
                self.plan_shot_match(&args)
            }
            "track_mask_region" => {
                let args: TrackMaskArgs = decode_args("track_mask_region", arguments)?;
                self.track_mask_region(&args)
            }
            "track_reframe_subject" => {
                let args: TrackReframeArgs = decode_args("track_reframe_subject", arguments)?;
                self.track_reframe_subject(&args)
            }
            "get_timeline_storyboard" => {
                let args: StoryboardArgs = decode_args("get_timeline_storyboard", arguments)?;
                self.timeline_storyboard(args)
            }
            "get_transcript" => {
                let args: TranscriptArgs = decode_args("get_transcript", arguments)?;
                self.asset_transcripts(&[args.asset_id], args.page)
            }
            "get_transcripts" => {
                let args: TranscriptsArgs = decode_args("get_transcripts", arguments)?;
                self.asset_transcripts(&args.asset_ids, args.page)
            }
            "get_timeline_transcript" => {
                let args: dialogue_dispatch::TranscriptArgs =
                    decode_args("get_timeline_transcript", arguments)?;
                self.bound_transcript_filtered(args)
                    .map(approximate_word_timing)
            }
            "get_silences" => {
                let args: SilencesArgs = decode_args("get_silences", arguments)?;
                self.asset_silences(args.asset_id, args.min_duration_frames)
            }
            "get_timeline_silences" => {
                let args: TimelineSilencesArgs = decode_args("get_timeline_silences", arguments)?;
                self.timeline_silences(args.range, args.min_duration_frames)
            }
            "get_audio_levels" => {
                let args: AudioLevelsArgs = decode_args("get_audio_levels", arguments)?;
                self.audio_levels(&args)
            }
            "get_audio_spectrum" => {
                let args: AudioSpectrumArgs = decode_args("get_audio_spectrum", arguments)?;
                self.audio_spectrum(&args)
            }
            "get_scene_changes" => {
                let args: SceneChangesArgs = decode_args("get_scene_changes", arguments)?;
                self.asset_scene_changes(args.asset_id, args.min_confidence)
            }
            "get_timeline_scene_changes" => {
                let args: TimelineDerivedArgs =
                    decode_args("get_timeline_scene_changes", arguments)?;
                self.timeline_scene_changes(args.range)
            }
            "get_beats" => {
                let args: BeatsArgs = decode_args("get_beats", arguments)?;
                self.asset_beats(args.asset_id, args.min_strength)
            }
            "get_timeline_beats" => {
                let args: TimelineBeatsArgs = decode_args("get_timeline_beats", arguments)?;
                self.timeline_beats(args.range, args.min_strength)
            }
            "get_music_structure" => {
                let args: MusicStructureArgs = decode_args("get_music_structure", arguments)?;
                self.music_structure(&args)
            }
            "plan_dialogue_assembly" => {
                let args: DialogueAssemblyPlanArgs =
                    decode_args("plan_dialogue_assembly", arguments)?;
                self.plan_dialogue_assembly(&args)
            }
            "plan_beat_pacing" => {
                let args: BeatPacingPlanArgs = decode_args("plan_beat_pacing", arguments)?;
                self.plan_beat_pacing(args)
            }
            "plan_beat_montage" => {
                let args: BeatMontagePlanArgs = decode_args("plan_beat_montage", arguments)?;
                self.plan_beat_montage(&args)
            }
            "plan_music_fit" => {
                let args: MusicFitPlanArgs = decode_args("plan_music_fit", arguments)?;
                self.plan_music_fit(&args)
            }
            "plan_speaker_multicam" => {
                let args: SpeakerMulticamPlanArgs =
                    decode_args("plan_speaker_multicam", arguments)?;
                self.plan_speaker_multicam(args)
            }
            "plan_audio_ducking" => {
                let args: AudioDuckingPlanArgs = decode_args("plan_audio_ducking", arguments)?;
                self.plan_audio_ducking(&args)
            }
            "plan_audio_normalization" => {
                let args: AudioNormalizationPlanArgs =
                    decode_args("plan_audio_normalization", arguments)?;
                self.plan_audio_normalization(&args)
            }
            "plan_clip_fades" => {
                let args: ClipFadesPlanArgs = decode_args("plan_clip_fades", arguments)?;
                self.plan_clip_fades(&args)
            }
            "plan_motion" => {
                let args: MotionPlanArgs = decode_args("plan_motion", arguments)?;
                self.motion_plan(&args)
            }
            "preview_solo" => {
                // R25: a fixed-size refusal, never an echo of the input.
                let args: crate::solo::SoloArgs =
                    decode_args("preview_solo", arguments).map_err(|_| {
                        let data = serde_json::json!({"code": "solo_invalid_arguments"});
                        McpError::invalid_params("preview_solo: invalid arguments", Some(data))
                    })?;
                let (revision, document) = self.snapshot()?;
                if args.expected_revision != revision {
                    return Ok(revision_conflict_text(args.expected_revision, revision));
                }
                Ok(
                    match crate::solo::preview_solo(&*self.analysis, revision, &document, &args) {
                        Ok(strip) => strip.to_result(),
                        Err(error) => error.to_result(),
                    },
                )
            }
            "plan_room_tone_fill" => {
                let args: RoomToneFillPlanArgs = decode_args("plan_room_tone_fill", arguments)?;
                self.plan_room_tone_fill(&args)
            }
            "plan_dialogue_repair" => {
                let args: DialogueRepairPlanArgs = decode_args("plan_dialogue_repair", arguments)?;
                self.plan_dialogue_repair(&args)
            }
            "capture_room_tone" => {
                let args: CaptureRoomToneArgs = decode_args("capture_room_tone", arguments)?;
                self.capture_room_tone(&args)
            }
            "get_analysis_status" => {
                let args: AnalysisStatusArgs = decode_args("get_analysis_status", arguments)?;
                self.analysis_status(args.asset_id)
            }
            "get_caption_presets" => Ok(Self::caption_presets()),
            "get_captions" => {
                let args: CaptionListArgs = decode_args("get_captions", arguments)?;
                self.captions(args)
            }
            "plan_caption_corrections" => {
                let args: CaptionCorrectionPlanArgs =
                    decode_args("plan_caption_corrections", arguments)?;
                self.plan_caption_corrections(args)
            }
            "add_styled_captions" => {
                let args: StyledCaptionsArgs = decode_args("add_styled_captions", arguments)?;
                self.add_styled_captions(&args)
            }
            "get_qa_report" => Ok(self.qa_report()?),
            "get_delivery_variants" => Ok(Self::delivery_variants()),
            "get_delivery_profiles" => Ok(self.delivery_profiles()?),
            "get_delivery_conformance" => {
                let args: DeliveryConformanceArgs =
                    decode_args("get_delivery_conformance", arguments)?;
                self.delivery_conformance(&args)
            }
            "queue_export" => {
                let args: QueueExportArgs = decode_args("queue_export", arguments)?;
                self.queue_export(args)
            }
            "get_export_jobs" => Ok(self.export_jobs()),
            "cancel_export" => {
                let args: ExportJobArgs = decode_args("cancel_export", arguments)?;
                Ok(self.cancel_export(args.job_id))
            }
            "get_delivery_variant_storyboard" => {
                let args: DeliveryStoryboardArgs =
                    decode_args("get_delivery_variant_storyboard", arguments)?;
                self.delivery_variant_storyboard(args)
            }
            "get_editorial_readiness" => {
                let args: EditorialReadinessArgs =
                    decode_args("get_editorial_readiness", arguments)?;
                self.editorial_readiness(&args)
            }
            "request_analysis" => {
                let args: RequestAnalysisArgs = decode_args("request_analysis", arguments)?;
                self.request_analysis(args.asset_id, &args.kinds)
            }
            "cancel_analysis" => {
                let args: CancelAnalysisArgs = decode_args("cancel_analysis", arguments)?;
                self.cancel_analysis(args.asset_id, args.kind)
            }
            "apply_edit_plan" => {
                let args: EditPlanArgs = decode_args("apply_edit_plan", arguments)?;
                let operations = args
                    .operations
                    .into_iter()
                    .map(|operation| operation.0)
                    .collect::<Vec<_>>();
                self.apply_edit_plan(args.expected_revision, &operations)
            }
            "import_media" => {
                let args: ImportMediaArgs = decode_args("import_media", arguments)?;
                Ok(self.import_media(args.expected_revision, &args.path))
            }
            "relink_media" => {
                let args: RelinkMediaArgs = decode_args("relink_media", arguments)?;
                self.relink_media(&args)
            }
            "relink_asset" => Ok(error_text(
                "relink_asset is not exposed as a generated operation; use relink_media so the replacement is probed and hashed first",
            )),
            "add_lut_asset" => Ok(error_text(
                "add_lut_asset is not exposed as a generated operation; use import_lut_asset so the .cube bytes are parsed, hashed, and stored first",
            )),
            tool_name => {
                let revisioned = decode_operation(tool_name, arguments)
                    .map_err(|error| McpError::invalid_params(error.to_string(), None))?;
                let (actual_revision, document) = self.snapshot()?;
                if revisioned.expected_revision != actual_revision {
                    return Ok(revision_conflict_text(
                        revisioned.expected_revision,
                        actual_revision,
                    ));
                }
                if let Some(description) =
                    Self::confirmation_description(&document, &revisioned.operation)
                    && let Err(reason) = self.confirmations.confirm(tool_name, description)
                {
                    return Ok(error_text(format!(
                        "refused destructive tool {tool_name}: {reason}"
                    )));
                }
                Ok(self.apply_operation(
                    tool_name,
                    revisioned.expected_revision,
                    revisioned.operation,
                ))
            }
        }
    }

    fn confirmation_description(document: &Document, operation: &Operation) -> Option<String> {
        match operation {
            Operation::DeleteClip { clip } | Operation::RippleDeleteClip { clip } => Some(format!(
                "The agent wants to delete clip {clip}. This edit can be undone."
            )),
            Operation::RemoveTrack { track } => {
                let track = document
                    .tracks
                    .iter()
                    .find(|candidate| candidate.id == *track)?;
                if track.clips.is_empty() {
                    None
                } else {
                    Some(format!(
                        "The agent wants to remove track {} and its {} clip(s). This edit can be undone.",
                        track.id,
                        track.clips.len()
                    ))
                }
            }
            // IN2 §6 rule 5: the gate is widened from three variants to all
            // **seven** `is_destructive_operation` names. Before this, these
            // four passed ungated and destroyed a bin, a string-out, a sync
            // group or a bus with no confirmation at all.
            Operation::RemoveBin { bin } => Some(format!(
                "The agent wants to remove bin {bin} and unfile its assets. This edit can be undone."
            )),
            Operation::RemoveStringOut { string_out } => Some(format!(
                "The agent wants to remove string-out {string_out}. This edit can be undone."
            )),
            Operation::RemoveSyncGroup { sync_group } => Some(format!(
                "The agent wants to remove sync group {sync_group}. This edit can be undone."
            )),
            Operation::RemoveAudioBus { bus } => Some(format!(
                "The agent wants to remove audio bus {bus} and its routing. This edit can be undone."
            )),
            // IN2 §6 rule 3's *"cannot drift"* made true by construction: the
            // arms above and `is_destructive_operation` are two spellings of
            // one list, and an eighth destructive variant added to the
            // predicate but not here would otherwise be destroyed with no
            // confirmation while the whole suite stayed green.
            other => {
                debug_assert!(
                    !crate::runtime::is_destructive_operation(other),
                    "{other:?} is destructive but has no confirmation sentence (IN2 §6 rule 3)"
                );
                None
            }
        }
    }

    fn document(&self) -> Result<Arc<Document>, McpError> {
        match self
            .core
            .request(Command::Query(Query::Document))
            .map_err(|error| McpError::internal_error(error.to_string(), None))?
        {
            Event::QueryResult(QueryResult::Document(document)) => Ok(document),
            _ => Err(McpError::internal_error(
                "Core returned the wrong query result",
                None,
            )),
        }
    }

    fn snapshot(&self) -> Result<(TimelineRevision, Arc<Document>), McpError> {
        match self
            .core
            .request(Command::Query(Query::Snapshot))
            .map_err(|error| McpError::internal_error(error.to_string(), None))?
        {
            Event::QueryResult(QueryResult::Snapshot { revision, document }) => {
                Ok((revision, document))
            }
            _ => Err(McpError::internal_error(
                "Core returned the wrong snapshot query result",
                None,
            )),
        }
    }

    /// The session incident log, for reading.
    fn incident_log(&self) -> Result<std::sync::RwLockReadGuard<'_, IncidentLog>, McpError> {
        self.incidents
            .read()
            .map_err(|_| McpError::internal_error("the incident log stopped", None))
    }

    /// The session incident log, for recording an outcome.
    fn incident_log_mut(&self) -> Result<std::sync::RwLockWriteGuard<'_, IncidentLog>, McpError> {
        self.incidents
            .write()
            .map_err(|_| McpError::internal_error("the incident log stopped", None))
    }

    /// IN1 §6.2: the open incidents of this project at one exact revision.
    ///
    /// The incidents come from the session's own [`IncidentLog`] and are never
    /// derived by re-classifying the document's assets: that is the bare
    /// classifier IN1 §2.4 rule 32 forbids, and it would report a white-point
    /// incident for every correctly tagged source (IN1 §6.5 rule 24).
    fn get_incidents(&self, args: &GetIncidentsArgs) -> Result<CallToolResult, McpError> {
        let (revision, _) = self.snapshot()?;
        if let Some(expected) = args.expected_revision {
            let expected = TimelineRevision(expected);
            if expected != revision {
                return Ok(revision_conflict_text(expected, revision));
            }
        }
        let log = self.incident_log()?;
        let incidents = if args.include_resolved {
            log.all().collect::<Vec<_>>()
        } else {
            log.open().collect::<Vec<_>>()
        };
        Ok(success_structured(
            format!(
                "{} incident(s) at timeline_revision={revision}",
                incidents.len()
            ),
            serde_json::json!({
                "timeline_revision": revision,
                "incidents": incidents,
                "open_count": log.open_count(),
                "next": IN1_INCIDENTS_NEXT,
            }),
        ))
    }

    /// IN1 §6.3: record the outcome of work the caller already did.
    ///
    /// This capability **never** applies an operation itself. It records an
    /// outcome against an edit the caller made through `prepare_edit_plan` and
    /// `commit_edit_plan` or through the application's own router, which keeps
    /// the single mutation path -- `Command::Do*` through the core actor --
    /// and keeps this handler free of the edit-plan machinery
    /// (IN1 §6.3 rule 18).
    fn resolve_incident(&self, args: &ResolveIncidentArgs) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let expected = TimelineRevision(args.expected_revision);
        // IN1 §6.3 rule 15: `expected_revision` is not optional and a stale
        // call must not touch the log.
        if expected != revision {
            return Ok(revision_conflict_text(expected, revision));
        }
        let id = IncidentId(args.incident_id);
        let mut log = self.incident_log_mut()?;
        let Some(incident) = log.get(id).cloned() else {
            return Ok(incident_error(
                "incident_not_found",
                &format!("no incident {id} is open or resolved for this project"),
                "incident_id",
                &args.incident_id.to_string(),
                "an incident id returned by get_incidents",
                "Call get_incidents at the current timeline_revision and resolve one of the ids it returns.",
            ));
        };
        if let Some(refusal) = verify_claimed_outcome(&incident, &document, args.outcome) {
            return Ok(refusal);
        }
        log.resolve(id, args.outcome.outcome());
        // IN1 §2.3 rule 20 erratum: `telemetry_mut` is the single write path
        // for an incident's telemetry. The resolving call is itself the one
        // tool call this slice can honestly count; `resolved_after` stays the
        // router's to stamp, because the session origin lives inside the log
        // (IN1 §5.2 rule 12).
        if let Some(telemetry) = log.telemetry_mut(id) {
            telemetry.tool_calls = telemetry.tool_calls.saturating_add(1);
        }
        let resolved = log.get(id).cloned();
        Ok(success_structured(
            format!(
                "recorded incident {id} as {} at timeline_revision={revision}",
                args.outcome.as_str()
            ),
            serde_json::json!({
                "timeline_revision": revision,
                "incident": resolved,
                "open_count": log.open_count(),
                "note": args.note,
            }),
        ))
    }

    /// IN2 §4.1: record this session's branch as a typed proposal for one
    /// incident.
    ///
    /// **The branch *is* the proposal.** The session edits its branch through
    /// the ordinary `prepare_edit_plan` / `commit_edit_plan` path, and this
    /// handler snapshots the leased applied-delta query — the operations still
    /// represented by the branch's undo stack, so an edit the session undid is
    /// not proposed, and, because the branch was spawned with an empty
    /// `op_log`, "since `spawn_at`" is the whole list. It is the same list
    /// `TimelineBranch::compare` reads and the same one `apply_to_live`
    /// replays.
    ///
    /// **It does not resolve the incident, it does not change its state, and
    /// it does not block on a person.** No MCP handler in this contract blocks
    /// on a person: the application applies an approved proposal and the
    /// application records every outcome.
    ///
    /// The six refusals, in order: `incident_not_found`,
    /// `incident_not_investigating`, `proposal_empty`, `proposal_too_large`,
    /// `proposal_destructive` and `proposal_already_recorded`. Three of them
    /// are core's own [`kinewright_core::RecordProposalError`] variants mapped
    /// one-to-one, so the handler answers them from the writer's return rather
    /// than re-deriving them; the cap, the empty refusal and the destructive
    /// check are this handler's, run over the branch's applied list **before**
    /// anything is recorded (IN2 §4.1 rule 6, erratum A-R7).
    fn propose_fix(&self, args: &ProposeFixArgs) -> Result<CallToolResult, McpError> {
        let Some(investigator) = self.investigator else {
            // The seventh refusal IN2 §4.1 rule 6 does not count, given the
            // same shape as the six so an agent can branch on it (erratum
            // D-R62, reviewers' N1/N2). It is unreachable from an investigator
            // server by construction and fail-closed on every other one.
            return Ok(propose_fix_error(
                "investigator_context_missing",
                "this server is not an investigator session",
                "incident_id",
                &args.incident_id.to_string(),
                "a call made on a server started by McpServer::start_investigator_session",
                "Nothing here can record a proposal; report what you found and stop.",
            ));
        };
        let id = IncidentId(args.incident_id);
        // Refusals 1 and 2 are read under a read guard that is dropped before
        // any core request: IN2 §4.4 rule 18's lock discipline holds on this
        // side of the seam too, because the user-interface thread reads this
        // same lock every frame.
        {
            let log = self.incident_log()?;
            let Some(incident) = log.get(id) else {
                return Ok(record_proposal_refusal(RecordProposalError::NotFound, id));
            };
            if incident.state != IncidentState::Investigating {
                return Ok(record_proposal_refusal(
                    RecordProposalError::NotInvestigating,
                    id,
                ));
            }
        }

        let operations = self.applied_branch_operations()?;
        if operations.is_empty() {
            return Ok(propose_fix_error(
                "proposal_empty",
                "this session's branch carries no applied operation",
                "operations",
                "0",
                &format!("1..={INVESTIGATOR_MAX_PROPOSAL_OPERATIONS}"),
                "Commit the edits that fix the incident to this session's branch with prepare_edit_plan and commit_edit_plan, then call propose_fix once.",
            ));
        }
        if operations.len() > INVESTIGATOR_MAX_PROPOSAL_OPERATIONS {
            return Ok(propose_fix_error(
                "proposal_too_large",
                &format!(
                    "this session's branch carries {} operations, more than a proposal may hold",
                    operations.len()
                ),
                "operations",
                &operations.len().to_string(),
                &format!("1..={INVESTIGATOR_MAX_PROPOSAL_OPERATIONS}"),
                "Undo the branch edits that are not part of the smallest fix, then call propose_fix again.",
            ));
        }
        // IN2 §6 rule 3, check (ii): the second net behind the branch server's
        // own broker, run before anything is recorded.
        if let Some(destructive) = operations
            .iter()
            .find(|operation| crate::runtime::is_destructive_operation(operation))
        {
            return Ok(propose_fix_error(
                "proposal_destructive",
                "an investigator session may not propose a destructive operation",
                "operations",
                operation_tool_name(destructive),
                "an operation outside the seven destructive variants",
                "Undo the destructive branch edit and propose a fix that does not remove a clip, track, bin, string-out, sync group or audio bus.",
            ));
        }

        let summary = truncate_to_serialized_bytes(
            &proposal_summary(&operations),
            INVESTIGATOR_EXPLANATION_CEILING_BYTES,
        );
        let explanation =
            truncate_to_serialized_bytes(&args.explanation, INVESTIGATOR_EXPLANATION_CEILING_BYTES);
        let proposal = IncidentProposal {
            operation_count: operations.len(),
            // The incident owns its capped proposal independently of the query lease.
            operations: Vec::from(operations.operations()),
            summary: summary.clone(),
            explanation,
            base_revision: investigator.base_revision,
            stale: false,
        };
        let operation_count = proposal.operation_count;
        let mut log = self.incident_log_mut()?;
        if let Err(error) = log.record_proposal(id, proposal) {
            return Ok(record_proposal_refusal(error, id));
        }
        // IN1 §2.3 rule 20 erratum: `telemetry_mut` is the single write path
        // for an incident's telemetry, and this call is the one tool call the
        // handler can honestly count.
        if let Some(telemetry) = log.telemetry_mut(id) {
            telemetry.tool_calls = telemetry.tool_calls.saturating_add(1);
        }
        Ok(success_structured(
            format!(
                "recorded a {operation_count}-operation proposal for incident {id} at base revision {}",
                investigator.base_revision
            ),
            serde_json::json!({
                "incident_id": args.incident_id,
                "operation_count": operation_count,
                "base_revision": investigator.base_revision,
                "summary": summary,
                "next": IN2_PROPOSAL_NEXT,
            }),
        ))
    }

    /// The branch's applied operations: the proposal, exactly as
    /// `apply_to_live` would replay it.
    fn applied_branch_operations(
        &self,
    ) -> Result<kinewright_project::operation_history::OwnerOperations, McpError> {
        self.core
            .operations(false)
            .map_err(|error| McpError::internal_error(error.to_string(), None))
    }

    fn media_status(&self) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let assets = document
            .media_pool
            .iter()
            .map(|asset| {
                serde_json::json!({
                    "asset_id": asset.id.0,
                    "path": asset.path,
                    "persisted_fingerprint": asset.source_fingerprint,
                    "availability": self.analysis.media_availability(asset),
                    "analysis_jobs": self.analysis.analysis_jobs(asset),
                })
            })
            .collect::<Vec<_>>();
        let value = serde_json::json!({
            "timeline_revision": revision.0,
            "preview": {
                "mode": "in_memory",
                "max_width": MEDIA_PREVIEW_MAX_WIDTH,
                "persistent": false,
                "generated_proxy_supported": false,
            },
            "assets": assets,
        });
        Ok(success_structured(
            format!(
                "media status at timeline revision {}: {} asset(s), preview mode=in_memory max_width={} persistent=false generated_proxy_supported=false",
                revision,
                value["assets"].as_array().map_or(0, Vec::len),
                MEDIA_PREVIEW_MAX_WIDTH,
            ),
            value,
        ))
    }

    fn cache_status(&self) -> Result<CallToolResult, McpError> {
        let inventory: MediaCacheInventory = self.analysis.cache_inventory();
        let value = serde_json::to_value(&inventory)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        Ok(success_structured(
            format!("media cache status: {} family(s)", inventory.families.len()),
            value,
        ))
    }

    fn clear_media_cache(&self, family: MediaCacheFamily) -> Result<CallToolResult, McpError> {
        match self.analysis.clear_cache(family) {
            Ok(result) if !result.supported => {
                let generated_proxy = family == MediaCacheFamily::GeneratedProxy;
                let code = if generated_proxy {
                    "unsupported_generated_proxy"
                } else {
                    "unsupported_cache_family"
                };
                Ok(error_structured(
                    format!("cannot clear {family:?} media cache: {code}"),
                    serde_json::json!({
                        "family": family,
                        "supported": false,
                        "code": code,
                        "message": result.note,
                    }),
                ))
            }
            Ok(result) => {
                let value = serde_json::to_value(&result)
                    .map_err(|error| McpError::internal_error(error.to_string(), None))?;
                Ok(success_structured(
                    format!(
                        "cleared {:?} media cache: {} file(s), {} byte(s)",
                        family, result.removed_file_count, result.removed_bytes
                    ),
                    value,
                ))
            }
            Err(error) if error == kinewright_core::MediaError::NotImplemented => {
                let generated_proxy = family == MediaCacheFamily::GeneratedProxy;
                let code = if generated_proxy {
                    "unsupported_generated_proxy"
                } else {
                    "unsupported_cache_family"
                };
                Ok(error_structured(
                    format!("cannot clear {family:?} media cache: {code}"),
                    serde_json::json!({
                        "family": family,
                        "supported": false,
                        "code": code,
                        "message": error.to_string(),
                    }),
                ))
            }
            Err(error) => Ok(error_structured(
                format!("could not clear {family:?} media cache: {error}"),
                serde_json::json!({
                    "family": family,
                    "supported": true,
                    "code": "cache_clear_failed",
                    "message": error.to_string(),
                }),
            )),
        }
    }

    fn relink_media(&self, args: &RelinkMediaArgs) -> Result<CallToolResult, McpError> {
        let (actual_revision, document) = self.snapshot()?;
        if args.expected_revision != actual_revision {
            return Ok(revision_conflict_text(
                args.expected_revision,
                actual_revision,
            ));
        }
        let Some(current) = document.asset(args.asset_id) else {
            return Ok(error_text(format!(
                "asset {} does not exist",
                args.asset_id
            )));
        };

        if kinewright_project::interchange::is_remote_locator(&args.path)
            || current.remote_locator.is_some()
        {
            return Ok(error_structured(
                "Use the editor's Relink dialog to replace remote media.",
                serde_json::json!({"code": "remote_path"}),
            ));
        }
        let probed = match self.analysis.probe(&args.path) {
            Ok(asset) => asset,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let candidate = RelinkCandidate {
            path: args.path.clone(),
            fingerprint: probed.source_fingerprint,
            kind: probed.kind,
            fps: probed.fps,
            duration: probed.duration,
            resolution: probed.resolution,
        };
        let operation = Operation::RelinkAsset {
            asset: args.asset_id,
            candidate,
            allow_unverified_source: args.allow_unverified_source,
        };
        let result = self.apply_operation("relink_media", args.expected_revision, operation);
        if result.is_error != Some(true)
            && let Ok((_, updated)) = self.snapshot()
            && let Some(updated_asset) = updated.asset(current.id)
        {
            self.request_asset_analysis(updated_asset.clone());
        }
        Ok(result)
    }

    fn apply_operation(
        &self,
        tool_name: &str,
        expected_revision: TimelineRevision,
        operation: Operation,
    ) -> CallToolResult {
        self.apply_operation_analyzing(tool_name, expected_revision, operation, true)
    }

    /// [`Self::apply_operation`], with the background analysis a newly pooled
    /// asset normally earns made optional.
    ///
    /// `analyze` is `false` for exactly one caller, `capture_room_tone`
    /// (AU5 §0 R112): a captured room tone is a second of noise the project
    /// wrote itself, and `request_asset_analysis` would queue a transcription
    /// on it — which, on a machine that has never transcribed anything, means
    /// downloading the speech model to read a file with no speech in it — plus
    /// a scene detection on an asset with no video and a beat detection on
    /// material chosen for having no events. The one analysis a room tone could
    /// use is a waveform, which is requested on demand by the surface that
    /// draws it, not here.
    fn apply_operation_analyzing(
        &self,
        tool_name: &str,
        expected_revision: TimelineRevision,
        operation: Operation,
        analyze: bool,
    ) -> CallToolResult {
        let imported_asset = match &operation {
            Operation::AddAsset { asset } if analyze => Some(asset.clone()),
            _ => None,
        };
        let before = self.snapshot().ok();
        if let Some(endpoint) = &self.task_endpoint {
            let Some((_, document)) = &before else {
                return error_text("task_scope: missing snapshot");
            };
            if let Err(error) = endpoint.validate_batch(document, std::slice::from_ref(&operation))
            {
                return error_text(error);
            }
        }
        if let Err(error) = self.check_batch_history(std::slice::from_ref(&operation)) {
            return error_text(error);
        }
        match self.core.request(Command::DoIfRevision {
            expected: expected_revision,
            operation,
            // IN1b §4 rule 3: the synchronous request reads its own reply, so
            // it has nothing to correlate.
            token: None,
        }) {
            Ok(Event::DocumentChanged { doc, revision, .. }) => {
                if self.publish_to_playback {
                    self.playback.set_document(Arc::clone(&doc));
                }
                if let Some(asset) = imported_asset {
                    self.request_asset_analysis(asset);
                }
                success_text(state_delta(
                    tool_name,
                    before.as_ref().map(|(_, document)| document.as_ref()),
                    &doc,
                    revision,
                ))
            }
            Ok(Event::OpRejected { error, .. }) => error_text(error.to_string()),
            Ok(Event::BatchRejected { error, .. }) => error_text(error.to_string()),
            Ok(Event::RevisionConflict {
                expected, actual, ..
            }) => revision_conflict_text(expected, actual),
            Ok(_) => error_text("Core returned the wrong operation result"),
            Err(error) => core_refusal_text(&error),
        }
    }

    fn import_media(&self, expected_revision: TimelineRevision, path: &Path) -> CallToolResult {
        let asset = match self.analysis.probe(path) {
            Ok(asset) => asset,
            Err(error) => return error_text(error.to_string()),
        };
        self.apply_operation(
            "import_media",
            expected_revision,
            Operation::AddAsset { asset },
        )
    }

    fn apply_edit_plan(
        &self,
        expected_revision: TimelineRevision,
        operations: &[Operation],
    ) -> Result<CallToolResult, McpError> {
        self.apply_edit_plan_observed(expected_revision, operations, || None, |_, _| {})
    }

    #[allow(clippy::too_many_lines, reason = "one revision-gated edit transaction")]
    fn apply_edit_plan_observed(
        &self,
        expected_revision: TimelineRevision,
        operations: &[Operation],
        validate: impl Fn() -> Option<CallToolResult>,
        mut observe: impl FnMut(TimelineRevision, &Document),
    ) -> Result<CallToolResult, McpError> {
        let (actual_revision, before) = self.snapshot()?;
        if expected_revision != actual_revision {
            return Ok(revision_conflict_text(expected_revision, actual_revision));
        }
        if let Some(endpoint) = &self.task_endpoint
            && let Err(error) = endpoint.validate_batch(&before, operations)
        {
            return Ok(error_text(if self.task_control.is_some() {
                format!(
                    "{}: {error}",
                    if crate::orchestration::tasks::is_liveness_refusal(&error) {
                        "consent_liveness"
                    } else {
                        "consent_policy"
                    }
                )
            } else {
                error
            }));
        }
        if let Err(error) = self.ensure_verified_patched_sources(&before, operations) {
            return Ok(error_text(error));
        }
        if operations
            .iter()
            .any(|operation| matches!(operation, Operation::RelinkAsset { .. }))
        {
            return Ok(error_text(
                "RelinkAsset cannot be submitted through apply_edit_plan; use relink_media so the replacement is probed and hashed first",
            ));
        }
        if operations
            .iter()
            .any(|operation| matches!(operation, Operation::AddLutAsset { .. }))
        {
            return Ok(error_text(
                "AddLutAsset cannot be submitted through apply_edit_plan; use import_lut_asset so the .cube bytes are parsed, hashed, and stored first",
            ));
        }
        if let Err(error) = self.check_batch_history(operations) {
            return Ok(error_text(error));
        }
        if let Some(refusal) = validate() {
            return Ok(refusal);
        }
        let confirmation = plan_confirmation_description(&before, operations);
        if self.task_control.is_none()
            && let Some(description) = confirmation.as_ref()
            && let Err(reason) = self
                .confirmations
                .confirm("apply_edit_plan", description.clone())
        {
            return Ok(error_text(format!(
                "refused destructive tool apply_edit_plan: {reason}"
            )));
        }
        let added_assets = operations
            .iter()
            .filter_map(|operation| match operation {
                Operation::AddAsset { asset } => Some(asset.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        if let Some(endpoint) = &self.task_endpoint
            && let Err(error) = endpoint.check_live()
        {
            return Ok(error_text(error));
        }
        if let Some(refusal) = validate() {
            return Ok(refusal);
        }
        let apply = || {
            self.core.request(Command::DoBatchIfRevision {
                expected: expected_revision,
                operations: operations.to_vec(),
            })
        };
        let event = if let Some(control) = &self.task_control {
            match control.apply_with_edit_consent(
                &self.confirmations,
                &self.core,
                expected_revision,
                &before,
                operations,
                confirmation.as_deref(),
            ) {
                Ok(result) => result,
                Err(error) => return Ok(error_text(error.to_string())),
            }
        } else {
            apply()
        };
        let event = match event {
            Ok(event) => event,
            Err(error) => return Ok(core_refusal_text(&error)),
        };
        Ok(match event {
            Event::DocumentChanged { doc, revision, .. } => {
                observe(revision, &doc);
                if self.publish_to_playback {
                    self.playback.set_document(Arc::clone(&doc));
                }
                for asset in added_assets {
                    self.request_asset_analysis(asset);
                }
                let footer = self.remaining_silence_footer(&doc);
                success_structured(
                    format!(
                        "{}{footer}",
                        render_plan_outcomes(
                            operations,
                            None,
                            Some(state_delta(
                                "apply_edit_plan",
                                Some(&before),
                                &doc,
                                revision,
                            )),
                        )
                    ),
                    serde_json::json!({"revision":revision,"affected_scope":committed_scope(&before,&doc,operations)}),
                )
            }
            Event::BatchRejected { error, .. } => {
                error_text(render_plan_outcomes(operations, Some(&error), None))
            }
            Event::RevisionConflict {
                expected, actual, ..
            } => revision_conflict_text(expected, actual),
            _ => error_text("Core returned the wrong edit-plan result"),
        })
    }

    fn request_asset_analysis(&self, asset: kinewright_core::MediaAsset) {
        self.analysis.request_transcription(asset.clone());
        self.analysis.request_silence_detection(asset.clone());
        self.analysis.request_scene_detection(asset.clone());
        self.analysis.request_beat_detection(asset);
    }

    fn caption_presets() -> CallToolResult {
        let presets = CaptionPreset::ALL.map(|preset| {
            let title = preset.title("Example caption");
            serde_json::json!({
                "id": preset.as_str(),
                "font_size_token": title.font_size_token,
                "color_token": title.color_token,
                "position": title.position.as_str(),
                "background_scrim": title.background_scrim,
                "motions": CaptionMotion::ALL.map(CaptionMotion::as_str),
            })
        });
        success_text(
            serde_json::to_string_pretty(&presets)
                .unwrap_or_else(|error| format!("could not serialize presets: {error}")),
        )
    }

    fn captions(&self, args: CaptionListArgs) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let range = args.range.map(|range| range.start..range.end);
        if let Some(range) = &range
            && (range.start < TimeCode::ZERO
                || range.end <= range.start
                || range.end > document.duration)
        {
            return Ok(error_text(format!(
                "caption range {}..{} is outside project range 0..{}",
                range.start.0, range.end.0, document.duration.0
            )));
        }
        let offset = args.offset.unwrap_or(0);
        let limit = args.limit.unwrap_or(50).clamp(1, 200);
        let mut captions = Vec::new();
        for track in &document.tracks {
            for clip in &track.clips {
                let ClipContent::Title(title) = &clip.content else {
                    continue;
                };
                let Some(preset) = title.caption_preset else {
                    continue;
                };
                let Ok(duration) = document.clip_duration(clip) else {
                    continue;
                };
                let Some(end) = clip.timeline_start.checked_add(duration) else {
                    continue;
                };
                if range.as_ref().is_some_and(|requested| {
                    end <= requested.start || clip.timeline_start >= requested.end
                }) {
                    continue;
                }
                captions.push((track.id, clip, title, preset, end));
            }
        }
        captions.sort_by_key(|(_, clip, _, _, _)| (clip.timeline_start, clip.id));
        let total = captions.len();
        let page = captions
            .into_iter()
            .skip(offset)
            .take(limit)
            .map(|(track, clip, title, preset, end)| {
                serde_json::json!({
                    "clip_id": clip.id,
                    "track_id": track,
                    "start_frame": clip.timeline_start,
                    "end_frame": end,
                    "text": title.text,
                    "preset": preset,
                })
            })
            .collect::<Vec<_>>();
        let next_offset = (offset + page.len() < total).then_some(offset + page.len());
        let mut rendered = format!(
            "timeline_revision={revision} captions_total={total} offset={offset} returned={} next_offset={next_offset:?}",
            page.len()
        );
        for caption in &page {
            let _ = write!(
                rendered,
                "\nclip={} track={} range={}..{} preset={} text={:?}",
                caption["clip_id"],
                caption["track_id"],
                caption["start_frame"],
                caption["end_frame"],
                caption["preset"].as_str().unwrap_or("unknown"),
                caption["text"].as_str().unwrap_or_default(),
            );
        }
        Ok(success_structured(
            rendered,
            serde_json::json!({
                "timeline_revision": revision,
                "total": total,
                "offset": offset,
                "limit": limit,
                "next_offset": next_offset,
                "captions": page,
            }),
        ))
    }

    fn plan_caption_corrections(
        &self,
        args: CaptionCorrectionPlanArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        if args.expected_revision != revision {
            return Ok(revision_conflict_text(args.expected_revision, revision));
        }
        if args.corrections.is_empty() || args.corrections.len() > 100 {
            return Ok(error_text(
                "caption correction plan requires between 1 and 100 corrections",
            ));
        }
        let mut seen = BTreeSet::new();
        let mut operations = Vec::with_capacity(args.corrections.len());
        for correction in args.corrections {
            if !seen.insert(correction.clip_id) {
                return Ok(error_text(format!(
                    "caption clip {} appears more than once",
                    correction.clip_id
                )));
            }
            if correction.text.trim().is_empty() {
                return Ok(error_text(format!(
                    "caption clip {} replacement text is empty",
                    correction.clip_id
                )));
            }
            let Some(clip) = document.clip(correction.clip_id) else {
                return Ok(error_text(format!(
                    "caption clip {} does not exist",
                    correction.clip_id
                )));
            };
            if !matches!(
                &clip.content,
                ClipContent::Title(title) if title.caption_preset.is_some()
            ) {
                return Ok(error_text(format!(
                    "clip {} is not a generated caption",
                    correction.clip_id
                )));
            }
            operations.push(Operation::SetTitleParam {
                clip: correction.clip_id,
                name: "text".to_owned(),
                value: ParamValue::Text(correction.text),
            });
        }
        let plan = match self.prepare_operations(revision, &document, operations) {
            Ok(plan) => plan,
            Err(error) => {
                return Ok(error_text(format!(
                    "caption corrections are invalid: {error}"
                )));
            }
        };
        Ok(success_structured(
            format!(
                "prepared {} caption correction(s) as edit plan {}; inspect the preview, then commit it at timeline revision {revision}",
                plan.preview.operation_count, plan.id,
            ),
            serde_json::json!({
                "timeline_revision": revision,
                "prepared_edit_plan": {
                    "plan_id": plan.id,
                    "expected_revision": revision,
                    "preview": plan.preview,
                },
            }),
        ))
    }

    fn add_styled_captions(&self, args: &StyledCaptionsArgs) -> Result<CallToolResult, McpError> {
        let expected_revision = args.expected_revision;
        let (actual_revision, document) = self.snapshot()?;
        if expected_revision != actual_revision {
            return Ok(revision_conflict_text(expected_revision, actual_revision));
        }
        if args.intent == CaptionIntent::EditedReadable && args.script.is_none() {
            return Ok(error_text(
                "edited_readable captions require an explicit authored script",
            ));
        }
        let position = match caption_position(args.position, args.subject_y_percent) {
            Ok(position) => Some(position),
            Err(error) => return Ok(error_text(error)),
        };
        let words = self
            .analysis
            .timeline_transcript(&document, None)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let words = dedup_timeline_words(words);
        let mut cues = caption_cues(&words, document.fps);
        clamp_caption_cues_to_duration(&mut cues, document.duration);
        if let Some(script) = args.script.as_deref() {
            cues = match authored_caption_cues(&cues, script) {
                Ok(cues) => cues,
                Err(error) => return Ok(error_text(error.to_string())),
            };
        }
        let operations = match animated_caption_operations_at(
            &document,
            &cues,
            args.preset,
            args.motion,
            position,
        ) {
            Ok(operations) => operations,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        self.apply_edit_plan(expected_revision, &operations)
    }

    fn qa_report(&self) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let report = qa_document(&document);
        let json = serde_json::to_string_pretty(&serde_json::json!({
            "timeline_revision": revision,
            "export_ready": report.export_ready(),
            "error_count": report.count(kinewright_core::QaSeverity::Error),
            "warning_count": report.count(kinewright_core::QaSeverity::Warning),
            "info_count": report.count(kinewright_core::QaSeverity::Info),
            "issues": report.issues,
        }))
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        Ok(success_text(json))
    }

    /// The saved project file path published to this session, if any.
    fn project_path(&self) -> Option<PathBuf> {
        self.project_path.read().ok().and_then(|slot| slot.clone())
    }

    fn delivery_variants() -> CallToolResult {
        let variants = DeliveryAspect::ALL.map(|aspect| {
            let (width, height) = aspect.resolution();
            serde_json::json!({
                "aspect": aspect,
                "label": aspect.as_str(),
                "resolution": {"width": width, "height": height},
                "framing": "deterministic cover crop with explicit focal point",
            })
        });
        success_text(
            serde_json::to_string_pretty(&variants)
                .unwrap_or_else(|error| format!("could not serialize variants: {error}")),
        )
    }

    fn delivery_profiles(&self) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let profiles = DeliveryProfile::ALL.map(|profile| {
            let settings = profile.export_settings(
                &document,
                DeliveryEncodeDepth::Eight,
                ExportCancellation::default(),
            );
            serde_json::json!({
                "id": profile.as_str(),
                "container": profile.container_extension(),
                "aspect": profile.aspect(),
                "resolution": {
                    "width": settings.resolution.0,
                    "height": settings.resolution.1,
                },
                "video_codec": settings.video_codec,
                "audio_codec": settings.audio_codec,
                "video_bitrate": settings.video_bitrate,
                "audio_bitrate": settings.audio_bitrate,
                "fps": {
                    "numerator": settings.fps.numerator(),
                    "denominator": settings.fps.denominator(),
                },
                "delivery_color": settings.delivery_color,
                "loudness_target": profile.loudness_target(),
            })
        });
        let structured = serde_json::json!({
            "timeline_revision": revision,
            "profiles": profiles,
        });
        Ok(success_structured(
            serde_json::to_string_pretty(&structured)
                .map_err(|error| McpError::internal_error(error.to_string(), None))?,
            structured,
        ))
    }

    fn delivery_conformance(
        &self,
        args: &DeliveryConformanceArgs,
    ) -> Result<CallToolResult, McpError> {
        let (revision, document) = self.snapshot()?;
        let report = match delivery_conformance(
            &document,
            args.profile,
            args.delivery_bit_depth,
            args.focus_x_percent,
            args.focus_y_percent,
        ) {
            Ok(report) => report,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let structured = serde_json::json!({
            "timeline_revision": revision,
            "export_ready": report.export_ready(),
            "delivery_color": report.delivery_color,
            "report": report,
        });
        Ok(success_structured(
            serde_json::to_string_pretty(&structured)
                .map_err(|error| McpError::internal_error(error.to_string(), None))?,
            structured,
        ))
    }

    fn editorial_readiness(
        &self,
        args: &EditorialReadinessArgs,
    ) -> Result<CallToolResult, McpError> {
        let minimum = args.min_silence_source_frames.unwrap_or(TimeCode(20));
        if args.check_silence && minimum <= TimeCode::ZERO {
            return Ok(error_text("min_silence_source_frames must be positive"));
        }
        if args.focus_x_percent > 100 || args.focus_y_percent > 100 {
            return Ok(error_text("delivery focus percentages must be in 0..=100"));
        }
        let (revision, document) = self.snapshot()?;
        let (cuttable, pending_silence_assets) = if args.check_silence {
            self.editorial_silence_evidence(&document, minimum)?
        } else {
            (Vec::new(), Vec::new())
        };
        let qa = qa_document(&document);
        let conformance = match delivery_conformance(
            &document,
            args.profile,
            DeliveryEncodeDepth::Eight,
            args.focus_x_percent,
            args.focus_y_percent,
        ) {
            Ok(report) => report,
            Err(error) => return Ok(error_text(error.to_string())),
        };
        let mut storyboard = self.editorial_readiness_storyboard(revision, &document, args)?;
        if storyboard.is_error == Some(true) {
            return Ok(storyboard);
        }
        let qa_errors = qa.count(kinewright_core::QaSeverity::Error);
        let conformance_errors = conformance
            .issues
            .iter()
            .filter(|issue| issue.severity == kinewright_core::QaSeverity::Error)
            .count();
        let qa_warnings = qa
            .issues
            .iter()
            .filter(|issue| issue.severity == kinewright_core::QaSeverity::Warning)
            .collect::<Vec<_>>();
        let conformance_warnings = conformance
            .issues
            .iter()
            .filter(|issue| issue.severity == kinewright_core::QaSeverity::Warning)
            .collect::<Vec<_>>();
        let ready = pending_silence_assets.is_empty()
            && cuttable.is_empty()
            && qa_errors == 0
            && conformance_errors == 0;
        let cuttable_json = cuttable
            .iter()
            .map(|span| {
                serde_json::json!({
                    "asset_id": span.asset,
                    "track_id": span.track,
                    "clip_id": span.clip,
                    "source_start": span.source_start,
                    "source_end": span.source_end,
                    "project_start": span.project_start,
                    "project_end": span.project_end,
                })
            })
            .collect::<Vec<_>>();
        let structured = serde_json::json!({
            "timeline_revision": revision,
            "ready": ready,
            "silence": {
                "checked": args.check_silence,
                "minimum_source_frames": minimum,
                "cuttable_count": cuttable.len(),
                "spans": cuttable_json,
                "pending_asset_ids": pending_silence_assets,
            },
            "qa": {
                "export_ready": qa.export_ready(),
                "error_count": qa_errors,
                "warning_count": qa_warnings.len(),
                "warning_issues": qa_warnings,
                "blocking_issues": qa.issues.iter().filter(|issue| issue.severity == kinewright_core::QaSeverity::Error).collect::<Vec<_>>(),
            },
            "delivery": {
                "profile": args.profile,
                "delivery_color": conformance.delivery_color,
                "export_ready": conformance.export_ready(),
                "resolution": conformance.resolution,
                "error_count": conformance_errors,
                "warning_count": conformance_warnings.len(),
                "warning_issues": conformance_warnings,
                "blocking_issues": conformance.issues.iter().filter(|issue| issue.severity == kinewright_core::QaSeverity::Error).collect::<Vec<_>>(),
            },
            "storyboard": storyboard.structured_content,
        });
        let summary = serde_json::to_string(&structured)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        let mut result = CallToolResult::success(vec![ContentBlock::text(summary)]);
        result.content.append(&mut storyboard.content);
        result.structured_content = Some(structured);
        Ok(result)
    }

    fn editorial_silence_evidence(
        &self,
        document: &Document,
        minimum: TimeCode,
    ) -> Result<(Vec<TimelineSilenceSpan>, Vec<AssetId>), McpError> {
        let transcripts = document
            .media_pool
            .iter()
            .filter_map(|asset| match self.analysis.transcript_status(asset) {
                TranscriptStatus::Ready(transcript) => Some((asset.id, transcript)),
                _ => None,
            })
            .collect::<BTreeMap<_, _>>();
        let pending = document
            .media_pool
            .iter()
            .filter(|asset| {
                !matches!(
                    self.analysis.silence_status(asset),
                    SilenceStatus::Ready(_) | SilenceStatus::NoAudio
                )
            })
            .map(|asset| asset.id)
            .collect::<Vec<_>>();
        let spans = self
            .analysis
            .timeline_silences(document, None, minimum)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        Ok((
            cuttable_timeline_silences(document, &spans, &transcripts, minimum),
            pending,
        ))
    }

    fn editorial_readiness_storyboard(
        &self,
        revision: TimelineRevision,
        document: &Document,
        args: &EditorialReadinessArgs,
    ) -> Result<CallToolResult, McpError> {
        let document = match document_for_delivery_profile(
            document,
            args.profile,
            args.focus_x_percent,
            args.focus_y_percent,
        ) {
            Ok(document) => Arc::new(document),
            Err(error) => return Ok(error_text(error.to_string())),
        };
        self.storyboard_for_document(
            revision,
            &document,
            StoryboardArgs {
                range: args
                    .storyboard
                    .range
                    .as_ref()
                    .map(|range| TranscriptRangeArgs {
                        start: range.start,
                        end: range.end,
                    }),
                frame_count: args.storyboard.frame_count,
                max_width: args.storyboard.max_width,
            },
            "editorial readiness storyboard",
            Some(serde_json::json!({
                "profile": args.profile,
                "focus_x_percent": args.focus_x_percent,
                "focus_y_percent": args.focus_y_percent,
                "resolution": {"width": document.resolution.0, "height": document.resolution.1},
            })),
        )
    }

    fn queue_export(&self, args: QueueExportArgs) -> Result<CallToolResult, McpError> {
        let Some(queue) = &self.export_queue else {
            return Ok(error_text(
                "agent exports are unavailable because this MCP server has no export backend",
            ));
        };
        let (actual_revision, document) = self.snapshot()?;
        if args.expected_revision != actual_revision {
            return Ok(revision_conflict_text(
                args.expected_revision,
                actual_revision,
            ));
        }
        if document
            .media_pool
            .iter()
            .any(|asset| paths_resolve_equal(&args.output_path, &asset.path))
        {
            return Ok(error_text(
                "refusing to export over a source media asset used by this project",
            ));
        }
        if args.overwrite {
            let description = format!(
                "The agent wants permission to replace the regular file at {} if it exists when this queued export starts.",
                args.output_path.display()
            );
            if let Err(reason) = self.confirmations.confirm("queue_export", description) {
                return Ok(error_text(format!(
                    "refused destructive tool queue_export: {reason}"
                )));
            }
        }
        let record = match queue.enqueue(
            &document,
            QueueExportRequest {
                output_path: args.output_path,
                profile: args.profile,
                focus_x_percent: args.focus_x_percent,
                focus_y_percent: args.focus_y_percent,
                overwrite: args.overwrite,
                verify: args.verify,
                delivery_bit_depth: args.delivery_bit_depth,
                normalize_loudness: args.normalize_loudness,
            },
        ) {
            Ok(record) => record,
            Err(error) => return Ok(export_queue_error_result(error)),
        };
        let structured = serde_json::json!({
            "timeline_revision": actual_revision.0,
            "job": record,
        });
        Ok(success_structured(
            format!(
                "queued export job {} from immutable timeline revision {} to {}",
                record.id.0,
                actual_revision.0,
                record.output_path.display(),
            ),
            structured,
        ))
    }

    fn export_jobs(&self) -> CallToolResult {
        let Some(queue) = &self.export_queue else {
            return error_text(
                "agent exports are unavailable because this MCP server has no export backend",
            );
        };
        let jobs = queue.list();
        success_structured(export_job_lines(&jobs), serde_json::json!({"jobs": jobs}))
    }

    fn cancel_export(&self, job_id: ExportJobId) -> CallToolResult {
        let Some(queue) = &self.export_queue else {
            return error_text(
                "agent exports are unavailable because this MCP server has no export backend",
            );
        };
        let Some(job) = queue.cancel(job_id) else {
            return error_text(format!("export job {} does not exist", job_id.0));
        };
        success_structured(
            format!("export job {} is now {:?}", job_id.0, job.state),
            serde_json::json!({"job": job}),
        )
    }

    /// Deterministic completion feedback: the plan result itself reports how
    /// much cuttable silence remains, so an agent asked to remove dead air
    /// cannot mistake a partial plan for a finished one.
    fn remaining_silence_footer(&self, document: &kinewright_core::Document) -> String {
        let Ok(spans) = self.analysis.timeline_silences(
            document,
            None,
            TimeCode(DEFAULT_MINIMUM_SILENCE_FRAMES),
        ) else {
            return String::new();
        };
        let mut cuttable = 0_usize;
        for span in &spans {
            let Some(asset) = document.asset(span.asset) else {
                continue;
            };
            let words = match self.analysis.transcript_status(asset) {
                TranscriptStatus::Ready(transcript) => Some(transcript),
                _ => None,
            };
            cuttable += crate::silence::shrink_silence_span_for_cutting_with_transcript(
                kinewright_core::SilenceSpan {
                    source_start: span.source_start,
                    source_end: span.source_end,
                },
                asset.fps,
                words.as_ref().map(|transcript| transcript.words.as_slice()),
            )
            .len();
        }
        let pending = document
            .media_pool
            .iter()
            .filter(|asset| {
                !matches!(
                    self.analysis.silence_status(asset),
                    SilenceStatus::Ready(_) | SilenceStatus::NoAudio
                )
            })
            .count();
        let mut footer = if cuttable == 0 {
            "\nno cuttable silence remains on the timeline".to_owned()
        } else {
            format!("\ncuttable silence spans remaining on the timeline: {cuttable}")
        };
        if pending > 0 {
            let _ = write!(footer, " (silence analysis pending for {pending} asset(s))");
        }
        footer
    }

    fn frame_at(&self, timecode: TimeCode) -> Result<CallToolResult, McpError> {
        let document = self.document()?;
        if let Some(error) = self.document_availability_error(&document, "frame proof") {
            return Ok(error);
        }
        if timecode < TimeCode::ZERO || timecode >= document.duration {
            return Ok(error_text(format!(
                "frame {} is outside project range 0..{}",
                timecode.0, document.duration.0
            )));
        }
        let image =
            match self
                .analysis
                .thumbnail_for_document(document, timecode, THUMBNAIL_MAX_WIDTH)
            {
                Ok(image) => image,
                Err(error) => return Ok(error_text(error.to_string())),
            };
        let png = encode_png(&image)?;
        Ok(CallToolResult::success(vec![
            ContentBlock::text(format!(
                "project frame {} ({}x{})",
                timecode.0, image.width, image.height
            )),
            ContentBlock::image(BASE64.encode(png), "image/png"),
        ]))
    }

    fn source_availability_error(
        &self,
        asset: &MediaAsset,
        consumer: &str,
    ) -> Option<CallToolResult> {
        let availability = self.analysis.media_availability(asset);
        if matches!(
            availability.kind,
            MediaAvailabilityKind::OnlineVerified | MediaAvailabilityKind::OnlineUnverified
        ) {
            return None;
        }
        Some(error_structured(
            format!(
                "{consumer} cannot read asset {} at {}: {:?}",
                asset.id,
                asset.path.display(),
                availability.kind
            ),
            serde_json::json!({
                "asset_id": asset.id.0,
                "path": asset.path,
                "availability": availability,
                "consumer": consumer,
            }),
        ))
    }

    fn ensure_verified_patched_sources(
        &self,
        document: &Document,
        operations: &[Operation],
    ) -> Result<(), String> {
        let asset_ids = operations
            .iter()
            .filter_map(|operation| match operation {
                Operation::PatchedThreePointEdit { asset, .. } => Some(*asset),
                _ => None,
            })
            .collect::<BTreeSet<_>>();
        self.ensure_verified_source_assets(document, &asset_ids)
    }

    fn ensure_verified_source_assets(
        &self,
        document: &Document,
        asset_ids: &BTreeSet<AssetId>,
    ) -> Result<(), String> {
        for asset_id in asset_ids {
            let Some(asset) = document.asset(*asset_id) else {
                return Err(format!(
                    "patched_three_point_edit references missing asset {asset_id}"
                ));
            };
            let availability = self.analysis.media_availability(asset);
            if availability.kind != MediaAvailabilityKind::OnlineVerified {
                return Err(format!(
                    "patched_three_point_edit requires asset {asset_id} to be online_verified at preparation and commit; current availability is {:?} ({})",
                    availability.kind,
                    availability
                        .reason
                        .as_deref()
                        .unwrap_or("no backend reason supplied")
                ));
            }
        }
        Ok(())
    }

    fn document_availability_error(
        &self,
        document: &Document,
        consumer: &str,
    ) -> Option<CallToolResult> {
        let mut inspected = BTreeSet::new();
        document.tracks.iter().find_map(|track| {
            track.clips.iter().find_map(|clip| {
                if matches!(clip.content, ClipContent::Title(_)) || !inspected.insert(clip.asset) {
                    return None;
                }
                document
                    .asset(clip.asset)
                    .and_then(|asset| self.source_availability_error(asset, consumer))
            })
        })
    }

    /// Resolve a production visual-layer identity back to its exact document
    /// clip. The media resolver owns interval, transition, freeze-frame, and
    /// overlap semantics; this lookup only joins its stable ids to metadata
    /// needed by the proof manifest.
    fn document_clip_on_track(
        document: &Document,
        track_id: TrackId,
        clip_id: ClipId,
    ) -> Option<&Clip> {
        document
            .tracks
            .iter()
            .find(|track| track.id == track_id)?
            .clips
            .iter()
            .find(|clip| clip.id == clip_id)
    }

    /// Every non-blocking reason one active proof layer falls outside the
    /// managed CC1 claim: each post-primary compatibility stage on the layer's
    /// effect chain.
    ///
    /// This covers non-selected layers too, so a proof can never present an
    /// unqualified managed claim for a composite that contains one.
    ///
    /// A blocking source profile is deliberately not reported here. It refuses
    /// the proof outright, so it is carried by the
    /// `active_layer_needs_color_override` error rather than by a warning that
    /// no successful response could ever contain.
    fn layer_compatibility_warnings(
        track_id: TrackId,
        clip: &Clip,
        asset: Option<AssetId>,
    ) -> Vec<serde_json::Value> {
        let mut warnings = Vec::new();
        warnings.extend(legacy_stage_warnings(clip).into_iter().map(|warning| {
            serde_json::json!({
                "track_id": track_id.0,
                "clip_id": clip.id.0,
                "asset_id": asset.map_or(serde_json::Value::Null, |asset| {
                    serde_json::json!(asset.0)
                }),
                "code": warning["code"].clone(),
                "blocking": false,
                "message": warning["message"].clone(),
                "effect_id": warning["effect_id"].clone(),
                "effect_index": warning["effect_index"].clone(),
                "name": warning["name"].clone(),
            })
        }));
        warnings
    }

    /// MO1 R20: propose one transform move as exact, unapplied operations.
    ///
    /// Evidence-only like the colour planners (no prepared plan — the caller
    /// submits the operations through `prepare_edit_plan` itself), with the
    /// R20 byte budget enforced on the way out: a proposal past 4 KiB fails
    /// closed with a summary that names the preset, the clip and the bytes,
    /// never a silently cut curve.
    fn motion_plan(&self, args: &MotionPlanArgs) -> Result<CallToolResult, McpError> {
        let (actual_revision, document) = self.snapshot()?;
        let plan = match crate::motion::plan_motion(&document, actual_revision, args) {
            Ok(plan) => plan,
            Err(MotionPlanError::RevisionConflict { expected, actual }) => {
                return Ok(revision_conflict_text(expected, actual));
            }
            Err(error) => {
                return Ok(error_structured(
                    format!("plan_motion rejected: {error}"),
                    serde_json::json!({
                        "code": error.code(),
                        "message": error.to_string(),
                        "details": error.details(),
                        "evidence_only": true,
                        "applied": false,
                    }),
                ));
            }
        };
        if let Some(endpoint) = &self.task_endpoint
            && let Err(error) = endpoint.validate_batch(&document, &plan.operations)
        {
            return Ok(error_text(error));
        }
        let operations = serde_json::to_value(&plan.operations)
            .map_err(|error| McpError::internal_error(error.to_string(), None))?;
        match crate::motion::motion_response(&plan, operations) {
            crate::motion::MotionProposal::Fits { text, body } => {
                Ok(success_structured(text, body))
            }
            crate::motion::MotionProposal::OverBudget { text, body } => {
                Ok(error_structured(text, body))
            }
        }
    }
}

impl ServerHandler for KinewrightMcp {
    fn get_info(&self) -> ServerInfo {
        if let Some(control) = &self.task_control {
            return ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
                .with_server_info(Implementation::new("kinewright", env!("CARGO_PKG_VERSION")))
                .with_instructions(format!(
                    "{}\nCurrent live reply metadata: {}",
                    crate::writer_host::codex_instructions::CODEX_INSTRUCTIONS,
                    control.reply(serde_json::json!({"initialized":true}), None)
                ));
        }
        ServerInfo::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("kinewright", env!("CARGO_PKG_VERSION")))
            .with_instructions(
                "Inspect with get_timeline_state. Open names already in the user request with one batched get_capability call; search only unnamed needs or after a miss. Load only needed schemas. Invoke capabilities through invoke_capability. For source/program patching, use plan_source_program_edit with explicit video_track and audio_track destinations; never reconstruct a dual V/A patch as two three_point_edit operations because that can double-ripple the timeline. When a planner returns prepared_edit_plan, inspect its preview and commit that plan id directly. Use prepare_edit_plan only for model-authored operations. Reinspect after revision conflicts. Frames are exact project integers.",
            )
    }

    fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<ListToolsResult, McpError>> + Send + '_ {
        let result = self
            .served_tools_for_instance()
            .map(ListToolsResult::with_all_items)
            .map_err(|error| McpError::internal_error(error.to_string(), None));
        std::future::ready(result)
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        let tools = if self.task_control.is_some() {
            self.served_tools_for_instance().ok()?
        } else {
            Self::served_tools().ok()?
        };
        tools.into_iter().find(|tool| tool.name == name)
    }

    fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> impl Future<Output = Result<CallToolResponse, McpError>> + Send + '_ {
        let legacy_peer = context
            .protocol_version()
            .as_ref()
            .is_none_or(|v| v.as_str() < rmcp::model::ProtocolVersion::V_2026_07_28.as_str());
        #[cfg(all(feature = "te1-eval", target_os = "linux"))]
        let evaluation_request = request.clone();
        let size_control = self.task_control.clone();
        let size_metrics = Arc::clone(&self.result_sizes);
        let capability = request
            .arguments
            .as_ref()
            .and_then(|a| a.get("name"))
            .and_then(serde_json::Value::as_str);
        let size_tool = crate::writer_host::task_mcp::product_tool_name(&request.name, capability);
        size_metrics
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .begin();
        let service = self.clone();
        #[cfg(feature = "eval-harness")]
        let ja_counts = Arc::clone(&self.ja_request_counts);
        #[cfg(feature = "eval-harness")]
        ja_counts[0].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let solo = (request.name == "invoke_capability")
            .then(|| request.arguments.as_ref()?.get("name")?.as_str())
            .flatten()
            == Some("preview_solo");
        // PF1 R-4 (review B F2): the client's cancellation reaches the media
        // requests the blocking handler makes (`cancellable_blocking`).
        let ct = context.ct.clone();
        async move {
            let handler = move || service.call_exposed_blocking(request);
            let joined = cancellable_blocking(ct.cancelled(), handler).await;
            // A panicked or cancelled handler becomes fixed text: its payload
            // may be unbounded or carry paths, and it still crosses ME4's
            // choke point below.
            let reply = joined.unwrap_or_else(|_| {
                Err(McpError::internal_error(
                    "tool call failed: handler panicked",
                    None,
                ))
            });
            let mut reply = if solo {
                bound_solo_reply(context.id, reply)
            } else {
                reply
            };
            #[cfg(feature = "eval-harness")]
            ja_counts[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let bytes = match &mut reply {
                Ok(value) => {
                    // rmcp strips this discriminator after dispatch for legacy peers.
                    let removed = value
                        .result_type
                        .take_if(|t| legacy_peer && t.is_complete());
                    let bytes = crate::runtime::serialized_size(value);
                    if removed.is_some() {
                        value.result_type = removed;
                    }
                    bytes
                }
                Err(value) => crate::runtime::serialized_size(value),
            };
            let native_recorded = size_control
                .as_ref()
                .is_none_or(|control| control.record_size(size_tool, bytes));
            {
                let mut metrics = size_metrics
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                metrics.record(size_tool, bytes);
                metrics.incomplete |= !native_recorded;
            }
            #[cfg(all(feature = "te1-eval", target_os = "linux"))]
            if let (Some(control), Ok(result)) = (&size_control, &reply) {
                let control = control.clone();
                let result = result.clone();
                tokio::task::spawn_blocking(move || {
                    control.eval_observe(
                        &evaluation_request.name,
                        serde_json::Value::Object(evaluation_request.arguments.unwrap_or_default()),
                        &result,
                    )
                })
                .await
                .map_err(|_| McpError::internal_error("eval observation worker failed", None))?
                .map_err(|e| McpError::internal_error(e.to_string(), None))?;
            }
            reply.map(Into::into)
        }
    }
}

/// PF1 R-4 (review B F2): run a blocking tool handler with an
/// [`AgentCancel`] token current on its thread, cancelled when `cancelled`
/// completes (rmcp's `ct` on `notifications/cancelled`, after which rmcp
/// keeps polling this future for the handler's reply) or when the future is
/// dropped unfinished (abandoned). Either way the handler's waiting media
/// requests stop and their queued jobs are discarded.
async fn cancellable_blocking<T: Send + 'static>(
    cancelled: impl Future<Output = ()>,
    handler: impl FnOnce() -> T + Send + 'static,
) -> Result<T, tokio::task::JoinError> {
    struct CancelOnExit(AgentCancel);
    impl Drop for CancelOnExit {
        fn drop(&mut self) {
            self.0.cancel();
        }
    }
    let cancel = AgentCancel::default();
    let _exit = CancelOnExit(cancel.clone());
    let scoped = cancel.clone();
    let task = tokio::task::spawn_blocking(move || scoped.scope(handler));
    tokio::pin!(task);
    tokio::select! {
        joined = &mut task => joined,
        () = cancelled => {
            cancel.cancel();
            task.await
        }
    }
}

#[cfg(any(target_os = "linux", test, feature = "te1-eval"))]
pub(crate) fn task_manifest_identity(
    role: crate::orchestration::orchestration_records::Role,
) -> Result<String, SchemaError> {
    Ok(kinewright_media::sha256_bytes(
        &serde_json::to_vec(&task_role_tools(role)?)
            .map_err(|error| SchemaError::UnknownTool(error.to_string()))?,
    ))
}

/// Measure the frozen surface for the Linux native task host.
#[cfg(target_os = "linux")]
pub(crate) fn te1_surface(
    role: crate::orchestration::orchestration_records::Role,
) -> kinewright_project::usage_measurement::Surface {
    let tools = task_role_tools(role).unwrap_or_default();
    let m = ToolSurfaceMetrics::measure(&tools);
    kinewright_project::usage_measurement::Surface {
        definitions: m.serialized_bytes,
        schemas: m.input_schema_bytes,
        descriptions: m.description_bytes,
        identity: kinewright_media::sha256_bytes(&serde_json::to_vec(&tools).unwrap_or_default()),
    }
}

/// Build the 7 compact descriptors in served (filtered-registry) order.
fn compact_tools_uncached() -> Vec<Tool> {
    vec![
        compact_get_timeline_state_tool(),
        compact_search_capabilities_tool(),
        compact_get_capability_tool(),
        compact_invoke_capability_tool(),
        compact_prepare_edit_plan_tool(),
        compact_commit_edit_plan_tool(),
        compact_discard_edit_plan_tool(),
    ]
}

/// The 7 compact descriptors, built once. Every `start` / `list_tools` /
/// `get_tool` call after the first is seven cheap `Arc`-cloning clones
/// instead of seven schemars builds — and instead of the 141 the legacy
/// full-registry-filtered path built.
static COMPACT_TOOLS_CACHE: OnceLock<Vec<Tool>> = OnceLock::new();

/// The 7 served descriptors in served order.
fn compact_tools_cached() -> Vec<Tool> {
    COMPACT_TOOLS_CACHE
        .get_or_init(compact_tools_uncached)
        .clone()
}

/// MO2 R25 (ME4): the one choke point every `preview_solo` reply crosses,
/// whatever its kind. Its size is the JSON-RPC message the transport
/// serializes, id included, plus [`crate::solo::SOLO_FRAMING_BYTES`]; over
/// budget, the minimal typed refusal replaces it whenever that is smaller.
fn bound_solo_reply(
    id: RequestId,
    reply: Result<CallToolResult, McpError>,
) -> Result<CallToolResult, McpError> {
    let wire = |message: &ServerJsonRpcMessage| {
        serde_json::to_vec(message).map_or(usize::MAX, |bytes| {
            bytes.len().saturating_add(crate::solo::SOLO_FRAMING_BYTES)
        })
    };
    let respond =
        |result, id| ServerJsonRpcMessage::response(ServerResult::CallToolResult(result), id);
    let fallback = respond(crate::solo::SoloError::minimal_result(), id.clone());
    let mut message = match reply {
        Ok(result) => respond(result, id),
        Err(error) => ServerJsonRpcMessage::error(error, Some(id)),
    };
    let size = wire(&message);
    if size > crate::solo::SOLO_WIRE_BUDGET_BYTES && wire(&fallback) < size {
        message = fallback;
    }
    match message {
        JsonRpcMessage::Response(JsonRpcResponse {
            result: ServerResult::CallToolResult(result),
            ..
        }) => Ok(result),
        JsonRpcMessage::Error(JsonRpcError { error, .. }) => Err(error),
        _ => unreachable!("built above as a tool result or an error"),
    }
}

#[cfg(test)]
mod cancel_tests {
    use std::time::{Duration, Instant};

    use super::*;

    /// A handler that hands out its current token, then waits (≤ 10 s) for
    /// it to be cancelled; returns whether it was.
    fn waiting_handler(
        tokens: std::sync::mpsc::Sender<AgentCancel>,
    ) -> impl FnOnce() -> bool + Send + 'static {
        move || {
            let token = AgentCancel::current().expect("a current token");
            tokens.send(token.clone()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(10);
            while !token.is_cancelled() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(1));
            }
            token.is_cancelled()
        }
    }

    /// Re-review B nit: the call's future abandoned (dropped unfinished,
    /// as when the transport drops the request) cancels the token its
    /// blocking handler runs under.
    #[tokio::test(flavor = "multi_thread")]
    async fn an_abandoned_call_cancels_its_handler() {
        let (tokens, token) = std::sync::mpsc::channel();
        let call = cancellable_blocking(std::future::pending(), waiting_handler(tokens));
        let abandoned = tokio::time::timeout(Duration::from_millis(200), call).await;
        assert!(abandoned.is_err(), "still waiting when dropped");
        let token = token.recv_timeout(Duration::from_secs(5)).unwrap();
        assert!(token.is_cancelled(), "dropping the future cancelled it");
    }

    /// The client's cancellation cancels the token, and the call still
    /// returns the handler's own reply.
    #[tokio::test(flavor = "multi_thread")]
    async fn a_client_cancellation_cancels_its_handler_and_awaits_it() {
        let (tokens, token) = std::sync::mpsc::channel();
        let (cancel, cancelled) = tokio::sync::oneshot::channel::<()>();
        let call = cancellable_blocking(
            async {
                let _ = cancelled.await;
            },
            waiting_handler(tokens),
        );
        let call = tokio::spawn(call);
        let token = tokio::task::spawn_blocking(move || token.recv().unwrap())
            .await
            .unwrap();
        assert!(!token.is_cancelled());
        cancel.send(()).unwrap();
        assert!(call.await.unwrap().unwrap(), "the handler saw the cancel");
    }
}

#[cfg(test)]
mod solo_bound_tests {
    use super::*;
    use crate::solo::{SOLO_FRAMING_BYTES, SOLO_WIRE_BUDGET_BYTES as WIRE, SoloError};

    /// What the choke point measures for `reply` sent with `id`.
    fn measure(id: &RequestId, reply: &Result<CallToolResult, McpError>) -> usize {
        let message = match reply.clone() {
            Ok(result) => {
                ServerJsonRpcMessage::response(ServerResult::CallToolResult(result), id.clone())
            }
            Err(error) => ServerJsonRpcMessage::error(error, Some(id.clone())),
        };
        serde_json::to_vec(&message).unwrap().len() + SOLO_FRAMING_BYTES
    }

    fn id_of(bytes: usize) -> RequestId {
        RequestId::String("i".repeat(bytes - 2).into())
    }

    fn is_minimal(reply: &Result<CallToolResult, McpError>) -> bool {
        reply.as_ref().is_ok_and(|result| {
            result.structured_content == Some(serde_json::json!({"code": "solo_over_budget"}))
        })
    }

    /// N24 (B1): a success reply at R25−1 and R25 is kept and at R25+1 is
    /// the minimal refusal, pinned without the render's timing field.
    #[test]
    fn success_boundary_exact() {
        let id = RequestId::Number(7);
        let success = |n| {
            Ok(CallToolResult::success(vec![ContentBlock::text(
                "x".repeat(n),
            )]))
        };
        let overhead = measure(&id, &success(0));
        for delta in [-1_isize, 0, 1] {
            let reply = success((WIRE - overhead).saturating_add_signed(delta));
            assert_eq!(measure(&id, &reply), WIRE.saturating_add_signed(delta));
            let bounded = bound_solo_reply(id.clone(), reply.clone());
            if delta > 0 {
                assert!(is_minimal(&bounded), "success at R25{delta:+}");
            } else {
                assert_eq!(bounded, reply, "success at R25{delta:+}");
            }
        }
    }

    /// N24 (S2): an error larger than the minimal refusal is measured with
    /// its id: kept at exactly R25, substituted at id + 303 one byte later
    /// and in the residual.
    #[test]
    fn error_reply_bound_with_its_id() {
        let error = || Err(McpError::internal_error("e".repeat(2000), None));
        let overhead = measure(&id_of(2), &error()) - 2;
        let minimal = measure(&id_of(2), &Ok(SoloError::minimal_result())) - 2;
        assert_eq!(minimal, 303);
        assert!(overhead > minimal);
        for id_bytes in [WIRE - overhead, WIRE - overhead + 1, WIRE - minimal + 1] {
            let bounded = bound_solo_reply(id_of(id_bytes), error());
            if id_bytes + overhead <= WIRE {
                assert_eq!(bounded, error(), "id {id_bytes}");
            } else {
                assert!(is_minimal(&bounded), "id {id_bytes}");
                assert_eq!(measure(&id_of(id_bytes), &bounded), id_bytes + minimal);
            }
        }
    }

    /// Every typed solo refusal, a 2,000-byte render failure included,
    /// becomes the minimal refusal at id + 303 around the residual edge.
    #[test]
    fn every_solo_error_exact_bound() {
        use kinewright_core::ClipId;
        for error in [
            SoloError::SoloClipNotVisible {
                clip: ClipId(1),
                reason: "missing",
            },
            SoloError::SoloWindowEmpty { clip: ClipId(1) },
            SoloError::InvalidSamples(0),
            SoloError::RenderFailed("x".repeat(2000)),
            SoloError::SoloOverBudget {
                limit: "pixels",
                observed: 9,
                allowed: 8,
            },
        ] {
            for id_bytes in [WIRE - 304, WIRE - 303, WIRE - 302] {
                let bounded = bound_solo_reply(id_of(id_bytes), Ok(error.to_result()));
                assert!(is_minimal(&bounded), "{error:?} id {id_bytes}");
                assert_eq!(measure(&id_of(id_bytes), &bounded), id_bytes + 303);
            }
        }
    }
}

fn decode_args<T: for<'de> Deserialize<'de>>(
    tool_name: &str,
    arguments: JsonObject,
) -> Result<T, McpError> {
    serde_json::from_value(serde_json::Value::Object(arguments))
        .map_err(|error| McpError::invalid_params(format!("{tool_name}: {error}"), None))
}

fn clamp_caption_cues_to_duration(cues: &mut Vec<CaptionCue>, duration: TimeCode) {
    for cue in &mut *cues {
        cue.end = cue.end.min(duration);
    }
    cues.retain(|cue| cue.start < duration && cue.end > cue.start);
}

fn success_text(text: impl Into<String>) -> CallToolResult {
    CallToolResult::success(vec![ContentBlock::text(text)])
}

fn approximate_word_timing(mut result: CallToolResult) -> CallToolResult {
    if let Some(serde_json::Value::Object(payload)) = &mut result.structured_content {
        payload.insert(
            "word_timing".into(),
            serde_json::json!("approximate_transcript_intervals"),
        );
    }
    result
}

fn success_structured(text: impl Into<String>, value: serde_json::Value) -> CallToolResult {
    let mut result = success_text(text);
    result.structured_content = Some(value);
    result
}

/// AU3 §6.4: the `get_export_jobs` text, one line per fact rather than one
/// paragraph per job.
///
/// The first line is CC6's count, unchanged, so a caller that reads only the
/// summary reads exactly what it used to. A job then contributes an `audio`
/// line when its file was measured and a `normalization` line when the export
/// reported what it did — two independent facts: a job can be measured without
/// having been normalized (the common case, `target=none`), and a normalization
/// report can exist beside an unavailable measurement.
///
/// The target renders as both of its halves — `target=` for the integrated
/// LUFS and `ceiling=` for the true-peak ceiling — so the `true_peak=` beside
/// them has the one number it is judged against on the same line.
///
/// Every optional integer renders through [`render_optional_hundredths`], so a
/// silent file reads `lufs=none` rather than a zero it never measured. The
/// unavailable reasons are deliberately *not* rendered here: they are strings
/// of arbitrary length that would drown the summary, and they are on the
/// structured record for a caller that wants them.
fn export_job_lines(jobs: &[ExportJobRecord]) -> String {
    let mut lines = vec![format!("{} retained export job(s)", jobs.len())];
    for job in jobs {
        if let Some(audio) = &job.audio_verification {
            lines.push(format!(
                "job {} audio lufs={} true_peak={} lra={} target={} ceiling={} \
                 technical_pass={}",
                job.id.0,
                render_optional_hundredths(audio.measured.integrated_lufs_hundredths),
                render_optional_hundredths(audio.measured.true_peak_dbtp_hundredths),
                render_optional_hundredths(audio.measured.loudness_range_lu_hundredths),
                render_optional_hundredths(
                    audio.target.map(|target| target.integrated_lufs_hundredths)
                ),
                render_optional_hundredths(
                    audio
                        .target
                        .map(|target| target.true_peak_ceiling_dbtp_hundredths)
                ),
                audio.technical_pass,
            ));
        }
        if let Some(report) = &job.audio_report {
            lines.push(format!(
                "job {} normalization gain={} passes={} reduction={} on_target={} skipped={}",
                job.id.0,
                report.applied_gain_hundredths,
                report.limiter_passes,
                report.peak_reduction_hundredths,
                report.on_target,
                report.skipped_reason.as_deref().unwrap_or("none"),
            ));
        }
    }
    lines.join("\n")
}

/// AU1 §6.2: `none` for an unmeasurable (silent) stem, the raw hundredths
/// otherwise, so the text summary and the structured report agree. AU2 §6.2
/// reuses it for a band that measured silent; AU3 §4.1 for every optional
/// field of the QC report.
pub(crate) fn render_optional_hundredths(value: Option<i32>) -> String {
    value.map_or_else(|| "none".to_owned(), |value| value.to_string())
}

fn core_refusal_text(refusal: &kinewright_project::operation_actor::Refusal) -> CallToolResult {
    if refusal.error.is_capacity() {
        error_text(format!("history_capacity: {refusal}"))
    } else {
        error_text(refusal.to_string())
    }
}

fn error_text(text: impl Into<String>) -> CallToolResult {
    CallToolResult::error(vec![ContentBlock::text(text)])
}

fn error_structured(text: impl Into<String>, value: serde_json::Value) -> CallToolResult {
    let mut result = error_text(text);
    result.structured_content = Some(value);
    result
}

/// Turn one export-queue refusal into the structured result the agent reads.
///
/// Lifted out of `queue_export` so each CC4 rejection keeps its full typed
/// payload without the tool body growing past what one screen can hold.
fn export_queue_error_result(error: ExportQueueError) -> CallToolResult {
    match error {
        ExportQueueError::LutPreflight(report) => error_structured(
            report.summary(),
            serde_json::json!({
                "code": "lut_preflight_blocked",
                "message": report.summary(),
                "details": {
                    "field": "lut_assets",
                    "observed": report.issues,
                    "allowed": "every look a rendered frame could need hashes to its recorded sha256",
                    "recovery_action": "Call list_look_assets, then restore the store file or import a replacement and retarget the node before exporting.",
                    "checked_lut_assets": report.checked_lut_assets,
                },
                "applied": false,
            }),
        ),
        error @ ExportQueueError::LutStoreNotSaved => error_structured(
            format!("export blocked: {error}"),
            serde_json::json!({
                "code": "project_not_saved",
                "message": "this timeline carries a LUT node that could evaluate, but the project has no saved path, so its LUT store root cannot be derived (CC4 §2.2)",
                "details": {
                    "field": "project_path",
                    "observed": "project_not_saved",
                    "allowed": "a saved project file path such as <dir>/<stem>.kinewright",
                    "recovery_action": "Save the project first; the LUT store root is <dir>/<stem>.kinewright-assets and is derived from that path.",
                },
                "applied": false,
            }),
        ),
        ExportQueueError::LutStoreRootInvalid { reason } => error_structured(
            format!("export blocked: {reason}"),
            serde_json::json!({
                "code": "lut_store_root_invalid",
                "message": "this timeline carries a LUT node that could evaluate, and the project is saved, but the store root derived from its path is refused (CC4 §2.2)",
                "details": {
                    "field": "lut_store_root",
                    "observed": reason,
                    "allowed": "a writable <dir>/<stem>.kinewright-assets directory that is not a symbolic link",
                    "recovery_action": "Move the project to a directory where its <stem>.kinewright-assets store can be created, or remove the file or symlink occupying that path; the project is already saved, so saving it again cannot help.",
                },
                "applied": false,
            }),
        ),
        error => error_text(error.to_string()),
    }
}

/// The complete internal capability registry, for crate-level contract tests.
#[cfg(test)]
pub(crate) fn capability_registry_tools() -> Vec<Tool> {
    KinewrightMcp::capability_tools().expect("the capability registry must build")
}

fn paths_resolve_equal(left: &Path, right: &Path) -> bool {
    let resolved = |path: &Path| {
        if let Ok(canonical) = path.canonicalize() {
            return Some(canonical);
        }
        let absolute = if path.is_absolute() {
            path.to_owned()
        } else {
            std::env::current_dir().ok()?.join(path)
        };
        let parent = absolute.parent()?.canonicalize().ok()?;
        Some(parent.join(absolute.file_name()?))
    };
    let (Some(left), Some(right)) = (resolved(left), resolved(right)) else {
        return false;
    };
    #[cfg(windows)]
    {
        left.to_string_lossy()
            .eq_ignore_ascii_case(&right.to_string_lossy())
    }
    #[cfg(not(windows))]
    {
        left == right
    }
}

fn encode_png(image: &kinewright_core::RgbaImage) -> Result<Vec<u8>, McpError> {
    let mut png = Vec::new();
    PngEncoder::new(&mut png)
        .write_image(
            &image.pixels,
            image.width,
            image.height,
            ColorType::Rgba8.into(),
        )
        .map_err(|error| McpError::internal_error(error.to_string(), None))?;
    Ok(png)
}

#[cfg(test)]
mod tracking_tests {
    use super::*;

    fn box_frame(center: [u32; 2]) -> kinewright_core::RgbaImage {
        let width = 32;
        let height = 20;
        let mut pixels = vec![0_u8; usize::try_from(width * height * 4).unwrap()];
        for pixel in pixels.as_chunks_mut::<4>().0.iter_mut() {
            pixel[3] = 255;
        }
        for y in center[1] - 2..=center[1] + 2 {
            for x in center[0] - 2..=center[0] + 2 {
                let index = usize::try_from((y * width + x) * 4).unwrap();
                pixels[index..index + 4].copy_from_slice(&[220, 40, 10, 255]);
            }
        }
        kinewright_core::RgbaImage {
            width,
            height,
            pixels,
        }
    }

    /// CC5 §5.2's pixel → matte basis-point conversion, and the divergence
    /// from the tracker's own `extent − 1` denominator.
    ///
    /// The two are deliberately different functions: the tracker's names a
    /// *sample position* on a lattice, the matte's names a *fraction of the
    /// extent*. Asserting the divergence explicitly means a refactor cannot
    /// quietly swap them.
    #[test]
    fn matte_centre_conversion_uses_the_pixel_centre_over_the_full_extent() {
        assert_eq!(matte_track_centre_basis_points(0, 512), 10);
        // (255 + 0.5) * 10000 / 512 = 4990.234375 -> 4990
        assert_eq!(matte_track_centre_basis_points(255, 512), 4990);
        // (256 + 0.5) * 10000 / 512 = 5009.765625 -> 5010
        assert_eq!(matte_track_centre_basis_points(256, 512), 5010);
        // (511 + 0.5) * 10000 / 512 = 9990.234375 -> 9990
        assert_eq!(matte_track_centre_basis_points(511, 512), 9990);
        // extent 288: (144 + 0.5) * 10000 / 288 = 5017.361 -> 5017
        assert_eq!(matte_track_centre_basis_points(144, 288), 5017);

        for (pixel, extent, expected_divergence) in [
            (0_u32, 512_u32, 10_i64),
            (511, 512, 10),
            (0, 288, 17),
            (287, 288, 17),
        ] {
            let matte = matte_track_centre_basis_points(pixel, extent);
            let lattice = i64::from(pixel_to_basis_points(pixel, extent));
            assert_eq!(
                (matte - lattice).abs(),
                expected_divergence,
                "pixel {pixel} of {extent}: matte {matte} vs lattice {lattice}"
            );
        }
        assert_eq!(
            matte_track_centre_basis_points(255, 512),
            i64::from(pixel_to_basis_points(255, 512))
        );
    }

    /// CC5 §5.2: `box_percent` is the window bounding box *on the composite*,
    /// so it is doubled and rescaled by the layer scale.
    #[test]
    fn matte_track_box_percent_rescales_the_window_by_the_layer_scale() {
        // hw = 2500 bp = 0.25 of the width; 2 * 0.25 * 1.0 * 100 = 50 percent.
        assert_eq!(matte_track_box_percent(2_500, 1.0), 50);
        // At scale 0.5 the same window covers half as much of the composite.
        assert_eq!(matte_track_box_percent(2_500, 0.5), 25);
        assert_eq!(matte_track_box_percent(1_300, 1.0), 26);
        assert_eq!(matte_track_box_percent(1_800, 0.5), 18);
    }

    /// CC5 §5.2's normative conversion, pinned against the *compositor*, not
    /// against its own inverse.
    ///
    /// `compositor.wgsl` places the layer quad at NDC
    /// `p = q·scale + (offset_x, −offset_y)` and the fragment stage reads
    /// `uv.y = (1 − ndc.y)/2`, so the shader's y negation and the uv flip
    /// cancel and *both* axes carry `+offset/2`:
    ///
    /// `u_composite = scale·(u_layer − 0.5) + offset/2 + 0.5`.
    ///
    /// A round-trip test cannot see a sign error that appears in both
    /// directions, so every case here is a hand-worked absolute value.
    #[test]
    fn layer_transform_offsets_move_the_window_the_way_the_compositor_does() {
        let vertical_shift = LayerTransform {
            scale: 1.0,
            offset_x: 0.0,
            offset_y: 1.0,
        };
        assert_eq!(
            vertical_shift.composite_to_layer_basis_points([5_000, 10_000]),
            [5_000, 5_000]
        );
        // Forward, the same fact: the layer centre lands on the bottom edge.
        let composite = vertical_shift.layer_to_composite([0.5, 0.5]);
        assert!((composite[0] - 0.5).abs() < 1e-12, "{composite:?}");
        assert!((composite[1] - 1.0).abs() < 1e-12, "{composite:?}");

        // The symmetric x case, which was already right and must stay right.
        let horizontal_shift = LayerTransform {
            scale: 1.0,
            offset_x: 1.0,
            offset_y: 0.0,
        };
        assert_eq!(
            horizontal_shift.composite_to_layer_basis_points([10_000, 5_000]),
            [5_000, 5_000]
        );
        let composite = horizontal_shift.layer_to_composite([0.5, 0.5]);
        assert!((composite[0] - 1.0).abs() < 1e-12, "{composite:?}");
        assert!((composite[1] - 0.5).abs() < 1e-12, "{composite:?}");

        let negative_y = LayerTransform {
            scale: 1.0,
            offset_x: 0.0,
            offset_y: -1.0,
        };
        assert_eq!(
            negative_y.composite_to_layer_basis_points([5_000, 0]),
            [5_000, 5_000]
        );

        let both = LayerTransform {
            scale: 0.5,
            offset_x: 0.4,
            offset_y: -0.2,
        };
        let composite = both.layer_to_composite([0.25, 0.75]);
        assert!((composite[0] - 0.575).abs() < 1e-12, "{composite:?}");
        assert!((composite[1] - 0.525).abs() < 1e-12, "{composite:?}");
        assert_eq!(
            both.composite_to_layer_basis_points([5_750, 5_250]),
            [2_500, 7_500]
        );

        // And the two directions still compose to the identity.
        for (scale, offset_x, offset_y) in [(1.0, 0.0, 0.0), (0.5, 0.0, 0.0), (0.5, 0.4, -0.2)] {
            let transform = LayerTransform {
                scale,
                offset_x,
                offset_y,
            };
            for layer in [[0.5, 0.5], [0.25, 0.75], [0.1, 0.9]] {
                let composite = transform.layer_to_composite(layer);
                #[allow(clippy::cast_possible_truncation)]
                let basis_points = [
                    (composite[0] * 10_000.0).round() as i64,
                    (composite[1] * 10_000.0).round() as i64,
                ];
                let back = transform.composite_to_layer_basis_points(basis_points);
                #[allow(clippy::cast_possible_truncation)]
                let expected = [
                    (layer[0] * 10_000.0).round() as i64,
                    (layer[1] * 10_000.0).round() as i64,
                ];
                // One basis point of rounding at each of the two conversions.
                assert!(
                    (back[0] - expected[0]).abs() <= 2 && (back[1] - expected[1]).abs() <= 2,
                    "scale {scale} offset ({offset_x}, {offset_y}): {layer:?} -> {composite:?} -> {back:?}, expected {expected:?}"
                );
            }
        }
    }

    /// CC5 §5.2, worked by hand at `scale = 0.5`.
    ///
    /// A layer centre of `(0.25, 0.75)` sits at composite
    /// `(0.25 − 0.5)·0.5 + 0.5 = 0.375` and `(0.75 − 0.5)·0.5 + 0.5 = 0.625`,
    /// i.e. 3750 and 6250 basis points. Converting back must recover 2500 and
    /// 7500 exactly.
    #[test]
    fn layer_transform_matches_the_hand_worked_half_scale_case() {
        let transform = LayerTransform {
            scale: 0.5,
            offset_x: 0.0,
            offset_y: 0.0,
        };
        assert_eq!(
            transform.composite_to_layer_basis_points([3_750, 6_250]),
            [2_500, 7_500]
        );
        assert_eq!(
            transform.composite_to_layer_basis_points([0, 10_000]),
            [-5_000, 15_000]
        );
        // And the bounds clamp rather than wrapping.
        assert_eq!(
            transform.composite_to_layer_basis_points([-20_000, 30_000]),
            [
                kinewright_core::MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
                kinewright_core::MATTE_WINDOW_CENTER_MAX_BASIS_POINTS
            ]
        );
    }

    /// CC5 §5.2 / M40: the smoothing constants are pinned here, and the
    /// three-sample median filter's last-sample lag is reproduced by hand.
    #[test]
    fn matte_track_smoothing_uses_the_pinned_m40_constants_and_lags_the_last_sample() {
        // A dead zone deliberately lags, which is wrong for a matte.
        assert_eq!(MATTE_TRACK_DEAD_ZONE_BASIS_POINTS, 0);
        // 8 % of the frame between samples.
        assert_eq!(MATTE_TRACK_MAX_STEP_BASIS_POINTS, 800);

        // A steadily moving subject, 200 bp per sample.
        let observations = [1_000_i64, 1_200, 1_400, 1_600, 1_800];
        let smoothed = kinewright_core::stabilize_tracked_centres_basis_points(
            &observations,
            kinewright_core::MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
            kinewright_core::MATTE_WINDOW_CENTER_MAX_BASIS_POINTS,
            MATTE_TRACK_DEAD_ZONE_BASIS_POINTS,
            MATTE_TRACK_MAX_STEP_BASIS_POINTS,
        );
        assert_eq!(smoothed.len(), observations.len());
        assert!(
            smoothed[4] <= 1_600,
            "the last smoothed value must lag by one inter-sample displacement, was {}",
            smoothed[4]
        );
        assert_eq!(observations[4] - smoothed[4], 200);

        // One-sample noise is rejected, which was M40's first fix.
        let noisy = [5_000_i64, 5_000, 9_000, 5_000, 5_000];
        let filtered = kinewright_core::stabilize_tracked_centres_basis_points(
            &noisy,
            kinewright_core::MATTE_WINDOW_CENTER_MIN_BASIS_POINTS,
            kinewright_core::MATTE_WINDOW_CENTER_MAX_BASIS_POINTS,
            MATTE_TRACK_DEAD_ZONE_BASIS_POINTS,
            MATTE_TRACK_MAX_STEP_BASIS_POINTS,
        );
        assert!(
            filtered.iter().all(|value| *value == 5_000),
            "a single 9000 spike must not survive the median filter: {filtered:?}"
        );
    }

    /// CC5 §5.2: a layer whose scale or offset moves across the tracked range
    /// cannot be expressed as one affine map, so the tool refuses.
    #[test]
    fn static_layer_transform_refuses_a_keyframed_scale_or_offset() {
        let frames = [TimeCode(0), TimeCode(5), TimeCode(10)];

        // No transform effect at all is the identity.
        assert_eq!(
            resolve_static_layer_transform(&[], &frames).ok(),
            Some(LayerTransform::IDENTITY)
        );

        // A static transform resolves once and is accepted.
        let static_transform = [Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(2),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(50))]),
            keyframes: BTreeMap::new(),
        }];
        let resolved = resolve_static_layer_transform(&static_transform, &frames)
            .unwrap_or_else(|_| panic!("a static transform is one affine map"));
        assert!((resolved.scale - 0.5).abs() < f64::EPSILON);

        let mut constant = static_transform[0].clone();
        constant.keyframes.insert(
            "scale_percent".to_owned(),
            AutomationCurve {
                keyframes: vec![Keyframe {
                    at: TimeCode(0),
                    value: 50,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );
        assert!(resolve_static_layer_transform(&[constant], &frames).is_ok());

        // A moving scale is refused, with the field and both observed values.
        let mut moving = static_transform[0].clone();
        moving.keyframes.insert(
            "scale_percent".to_owned(),
            AutomationCurve {
                keyframes: vec![
                    Keyframe {
                        at: TimeCode(0),
                        value: 50,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: TimeCode(10),
                        value: 100,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            },
        );
        let unsupported = resolve_static_layer_transform(&[moving], &frames)
            .expect_err("a moving scale cannot be one affine map");
        assert_eq!(unsupported.field, "scale");
        assert_eq!(unsupported.observed["parameter"], "scale");
        assert_eq!(unsupported.observed["at_first_sample"], 0.5);
        assert_eq!(unsupported.observed["at_frame"], 5);

        // A moving offset is refused the same way.
        let mut moving_offset = static_transform[0].clone();
        moving_offset.keyframes.insert(
            "x_percent".to_owned(),
            AutomationCurve {
                keyframes: vec![
                    Keyframe {
                        at: TimeCode(0),
                        value: 0,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: TimeCode(10),
                        value: 20,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            },
        );
        assert_eq!(
            resolve_static_layer_transform(&[moving_offset], &frames)
                .err()
                .map(|unsupported| unsupported.field),
            Some("offset_x")
        );
    }

    /// CC5 §5.2, hand-worked: a tracked composite pixel becomes a *layer*
    /// control value through a fraction-of-extent read and the inverse of the
    /// compositor's placement, never through the tracker's `extent − 1`
    /// lattice.
    ///
    /// At `scale = 0.5` with `x_percent = y_percent = 20` the compositor
    /// accumulates `offset = 20 / 50 = 0.4` on both axes, so the forward map is
    /// `u_c = 0.5·(u_l − 0.5) + 0.2 + 0.5 = 0.5·u_l + 0.45` and its inverse is
    /// `u_l = 2·u_c − 0.9`.
    #[test]
    fn tracked_centre_converts_to_layer_space_as_a_fraction_of_the_extent() {
        let transform = LayerTransform {
            scale: 0.5,
            offset_x: 0.4,
            offset_y: 0.4,
        };

        let layer = tracked_centre_layer_unit([160, 125], 320, 180, transform);
        assert!(
            (layer[0] - 0.103_125).abs() < 1e-12,
            "x converted to {}",
            layer[0]
        );
        assert!(
            (layer[1] - 0.494_444_444_444_444_4).abs() < 1e-12,
            "y converted to {}",
            layer[1]
        );
        // 10.3125 percent rounds to 10; 1031.25 bp rounds to 1031.
        assert_eq!(layer_unit_to_percent(layer[0]), 10);
        assert_eq!(layer_unit_to_basis_points(layer[0]), 1_031);
        // 49.4444 percent rounds to 49; 4944.44 bp rounds to 4944.
        assert_eq!(layer_unit_to_percent(layer[1]), 49);
        assert_eq!(layer_unit_to_basis_points(layer[1]), 4_944);

        // Pixel 224 of 320: u_c = 224.5 / 320 = 0.7015625, u_l = 0.503125.
        let layer = tracked_centre_layer_unit([224, 125], 320, 180, transform);
        assert_eq!(layer_unit_to_percent(layer[0]), 50);
        assert_eq!(layer_unit_to_basis_points(layer[0]), 5_031);

        assert_eq!(pixel_to_percent(224, 320), 70);

        let identity = tracked_centre_layer_unit([0, 0], 320, 180, LayerTransform::IDENTITY);
        assert!((identity[0] - 0.001_562_5).abs() < 1e-12);
        assert_eq!(layer_unit_to_percent(identity[0]), 0);
        assert_eq!(layer_unit_to_basis_points(identity[0]), 16);
        // The middle of the raster agrees with the lattice to the percent.
        let middle = tracked_centre_layer_unit([160, 90], 320, 180, LayerTransform::IDENTITY);
        assert_eq!(layer_unit_to_percent(middle[0]), 50);
        assert_eq!(layer_unit_to_percent(middle[1]), 50);
        assert_eq!(
            layer_unit_to_percent(middle[0]),
            i64::from(pixel_to_percent(160, 320))
        );

        assert_eq!(layer_unit_to_percent(-0.02), 0);
        assert_eq!(layer_unit_to_percent(1.4), 100);
        assert_eq!(layer_unit_to_basis_points(-0.02), 0);
        assert_eq!(layer_unit_to_basis_points(1.4), 10_000);
    }

    /// CC5 §5.2: the mask and the reframe subject state a *full* extent in
    /// layer percent, so the composite template is that extent times the scale.
    /// Cross-checked against [`matte_track_box_percent`], whose input is a half
    /// extent in basis points: a 50 percent region is `hw = 2500 bp`.
    #[test]
    fn tracked_box_percent_rescales_the_template_by_the_layer_scale() {
        assert_eq!(tracked_box_percent(40, 1.0), 40);
        assert_eq!(tracked_box_percent(40, 0.5), 20);
        assert_eq!(tracked_box_percent(70, 0.5), 35);
        // Out of the tracker's 1..=75 band in both directions.
        assert_eq!(tracked_box_percent(50, 2.0), 100);
        assert_eq!(tracked_box_percent(4, 0.1), 0);
        // The same rule the matte window already uses.
        assert_eq!(
            tracked_box_percent(50, 0.5),
            matte_track_box_percent(2_500, 0.5)
        );
    }

    /// CC5 §5.2: per-frame resolution is what lets a *keyframed* transform be
    /// converted instead of refused. The same effect that
    /// `resolve_static_layer_transform` rejects resolves cleanly at each frame.
    #[test]
    fn resolve_layer_transform_at_follows_a_keyframed_scale() {
        let mut moving = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(2),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(100))]),
            keyframes: BTreeMap::new(),
        };
        moving.keyframes.insert(
            "scale_percent".to_owned(),
            AutomationCurve {
                keyframes: vec![
                    Keyframe {
                        at: TimeCode(0),
                        value: 100,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: TimeCode(40),
                        value: 50,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            },
        );
        let effects = [moving];
        // Linear from 100 to 50 over 40 frames: 100, 75, 50 at 0, 20, 40.
        for (frame, expected) in [(0_i64, 1.0_f64), (20, 0.75), (40, 0.5)] {
            let resolved = resolve_layer_transform_at(&effects, TimeCode(frame));
            assert!(
                (resolved.scale - expected).abs() < 1e-12,
                "frame {frame} resolved scale {}",
                resolved.scale
            );
            assert!(resolved.offset_x.abs() < f64::EPSILON);
            assert!(resolved.offset_y.abs() < f64::EPSILON);
        }
        // The static resolver still refuses it, which is why the two exist.
        assert!(
            resolve_static_layer_transform(&effects, &[TimeCode(0), TimeCode(40)]).is_err(),
            "a moving scale is not one affine map"
        );

        let static_chain = [Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(3),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([
                ("scale_percent".to_owned(), ParamValue::Integer(50)),
                ("x_percent".to_owned(), ParamValue::Integer(20)),
                ("y_percent".to_owned(), ParamValue::Integer(20)),
            ]),
            keyframes: BTreeMap::new(),
        }];
        let resolved = resolve_layer_transform_at(&static_chain, TimeCode(7));
        assert!((resolved.scale - 0.5).abs() < f64::EPSILON);
        assert!((resolved.offset_x - 0.4).abs() < f64::EPSILON);
        assert!((resolved.offset_y - 0.4).abs() < f64::EPSILON);
    }

    #[test]
    fn deterministic_tracker_follows_a_translated_region_exactly() {
        let previous = box_frame([8, 8]);
        let current = box_frame([13, 11]);
        let tracked = track_region(&previous, &current, [8, 8], [2, 2], 25);

        assert_eq!(tracked.center, [13, 11]);
        assert_eq!(tracked.confidence_basis_points, 10_000);
    }

    #[test]
    fn tracking_samples_include_the_exact_last_visible_frame() {
        assert_eq!(
            tracking_sample_frames(TimeCode(3)..TimeCode(15), 5),
            vec![TimeCode(3), TimeCode(6), TimeCode(10), TimeCode(14)]
        );
    }

    #[test]
    fn tracking_samples_distribute_non_divisible_spans_without_a_short_tail() {
        let frames = tracking_sample_frames(TimeCode(0)..TimeCode(12), 5);

        assert_eq!(
            frames,
            vec![TimeCode(0), TimeCode(3), TimeCode(7), TimeCode(11)]
        );
        let gaps = frames
            .windows(2)
            .map(|pair| pair[1].0 - pair[0].0)
            .collect::<Vec<_>>();
        assert_eq!(gaps, vec![3, 4, 4]);
        assert!(gaps.iter().all(|gap| *gap <= 5));
        assert!(gaps.windows(2).all(|pair| pair[0].abs_diff(pair[1]) <= 1));
    }

    #[test]
    fn tracking_samples_handle_short_ranges_and_exact_division() {
        assert_eq!(
            tracking_sample_frames(TimeCode(7)..TimeCode(10), 10),
            vec![TimeCode(7), TimeCode(9)]
        );
        assert_eq!(
            tracking_sample_frames(TimeCode(4)..TimeCode(15), 5),
            vec![TimeCode(4), TimeCode(9), TimeCode(14)]
        );
        assert_eq!(
            tracking_sample_frames(TimeCode(6)..TimeCode(7), 5),
            vec![TimeCode(6)]
        );
    }

    #[test]
    fn tracking_samples_are_unique_and_in_visible_range() {
        let frames = tracking_sample_frames(TimeCode(10)..TimeCode(31), 6);

        assert_eq!(frames.first(), Some(&TimeCode(10)));
        assert_eq!(frames.last(), Some(&TimeCode(30)));
        assert!(frames.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(frames.iter().all(|frame| (10..31).contains(&frame.0)));
    }

    #[test]
    fn tracked_subject_constraints_match_the_failed_vertical_crop_edges() {
        let constraint = tracked_subject_focus_constraint(
            TrackedSubjectBounds {
                at: TimeCode(69),
                left_basis_points: 2_392,
                right_basis_points: 4_902,
                top_basis_points: 1_442,
                bottom_basis_points: 4_520,
            },
            352,
            288,
            5_625,
        )
        .unwrap();

        assert_eq!(constraint.min_x_basis_points, 2_600);
        assert_eq!(constraint.max_x_basis_points, 4_693);
        assert_eq!(constraint.min_y_basis_points, 0);
        assert_eq!(constraint.max_y_basis_points, 10_000);
    }

    #[test]
    fn tracked_subject_constraints_preserve_the_right_edge_focus_plateau() {
        let constraint = tracked_subject_focus_constraint(
            TrackedSubjectBounds {
                at: TimeCode(235),
                left_basis_points: 1_921,
                right_basis_points: 4_432,
                top_basis_points: 3_557,
                bottom_basis_points: 6_635,
            },
            352,
            288,
            5_625,
        )
        .unwrap();

        assert_eq!(constraint.min_x_basis_points, 0);
        assert_eq!(constraint.max_x_basis_points, 4_222);
        assert_eq!(constraint.min_y_basis_points, 0);
        assert_eq!(constraint.max_y_basis_points, 10_000);
    }
}

#[cfg(test)]
mod reframe_geometry_tests {
    use super::*;

    fn crop_axis(focus_basis_points: i64, visible_basis_points: i64) -> (i64, i64) {
        let visible = visible_basis_points.clamp(1, 10_000);
        let maximum_left = 10_000 - visible;
        let left = focus_basis_points
            .saturating_sub(visible / 2)
            .clamp(0, maximum_left);
        (left, left + visible)
    }

    fn contains(
        focus_basis_points: i64,
        visible_basis_points: i64,
        subject_minimum: i64,
        subject_maximum: i64,
    ) -> bool {
        let (left, right) = crop_axis(focus_basis_points, visible_basis_points);
        left <= subject_minimum && right >= subject_maximum
    }

    #[test]
    fn tracked_subject_constraint_inverts_clamped_cover_crop_at_both_edges() {
        let subject = TrackedSubjectBounds {
            at: TimeCode(69),
            left_basis_points: 500,
            right_basis_points: 700,
            top_basis_points: 1_000,
            bottom_basis_points: 2_000,
        };
        let constraint = tracked_subject_focus_constraint(subject, 1_920, 1_080, 5_625)
            .expect("subject fits the vertical short crop");

        assert_eq!(
            (constraint.min_x_basis_points, constraint.max_x_basis_points),
            (0, 2_082)
        );
        assert_eq!(
            (constraint.min_y_basis_points, constraint.max_y_basis_points),
            (0, 10_000)
        );
        for focus in constraint.min_x_basis_points..=constraint.max_x_basis_points {
            assert!(contains(
                focus,
                3_165,
                i64::from(subject.left_basis_points),
                i64::from(subject.right_basis_points)
            ));
        }
        assert!(!contains(2_083, 3_165, 500, 700));

        let right_edge_subject = TrackedSubjectBounds {
            left_basis_points: 9_000,
            right_basis_points: 9_500,
            ..subject
        };
        let right_edge = tracked_subject_focus_constraint(right_edge_subject, 1_920, 1_080, 5_625)
            .expect("right-edge subject fits the crop");
        assert_eq!(
            (right_edge.min_x_basis_points, right_edge.max_x_basis_points),
            (7_917, 10_000)
        );
        for focus in right_edge.min_x_basis_points..=right_edge.max_x_basis_points {
            assert!(contains(focus, 3_165, 9_000, 9_500));
        }
        assert!(!contains(7_916, 3_165, 9_000, 9_500));
    }

    #[test]
    fn tracked_subject_constraint_uses_the_same_aspect_rounding_as_evaluator() {
        let subject = TrackedSubjectBounds {
            at: TimeCode(235),
            left_basis_points: 1_938,
            right_basis_points: 6_541,
            top_basis_points: 3_000,
            bottom_basis_points: 6_000,
        };
        let constraint = tracked_subject_focus_constraint(subject, 1_080, 1_920, 16_000)
            .expect("subject fits the tall crop");

        assert_eq!(
            (constraint.min_y_basis_points, constraint.max_y_basis_points),
            (4_242, 4_758)
        );
        for focus in constraint.min_y_basis_points..=constraint.max_y_basis_points {
            assert!(contains(focus, 3_516, 3_000, 6_000));
        }
    }
}

#[cfg(test)]
mod scope_tests {
    use super::*;

    #[test]
    fn scopes_are_exact_and_ignore_fully_transparent_pixels() {
        let scopes = scope_data(
            &kinewright_core::RgbaImage {
                width: 3,
                height: 1,
                pixels: vec![0, 0, 0, 255, 255, 255, 255, 255, 255, 0, 0, 0],
            },
            16,
        );
        assert_eq!(scopes["visible_pixel_count"], 2);
        assert_eq!(scopes["clipping_basis_points"]["black"], 5_000);
        assert_eq!(scopes["clipping_basis_points"]["white"], 5_000);
        assert_eq!(scopes["mean_milli"]["luma"], 127_500);
        assert_eq!(scopes["histograms"]["luma"][0], 1);
        assert_eq!(scopes["histograms"]["luma"][15], 1);
    }
}

/// Conservative JSON-pointer scope of the exact committed before/after pair.
/// Changed collections are covered by their parent path. Oversize or unavailable
/// projections cover the document root; reporting cannot undo an accepted edit.
fn committed_scope(
    before: &Document,
    after: &Document,
    operations: &[Operation],
) -> serde_json::Value {
    fn paths(
        before: &serde_json::Value,
        after: &serde_json::Value,
        path: &str,
        out: &mut Vec<String>,
        bytes: &mut usize,
    ) {
        if before == after || out.first().is_some_and(String::is_empty) {
            return;
        }
        if out.len() >= 256 || *bytes > 16_384 {
            out.clear();
            out.push(String::new());
            return;
        }
        match (before, after) {
            (serde_json::Value::Object(a), serde_json::Value::Object(b)) => {
                let keys: std::collections::BTreeSet<_> = a.keys().chain(b.keys()).collect();
                for key in keys {
                    let next = format!("{path}/{}", key.replace('~', "~0").replace('/', "~1"));
                    if let (Some(a), Some(b)) = (a.get(key), b.get(key)) {
                        paths(a, b, &next, out, bytes);
                    } else {
                        *bytes += next.len();
                        out.push(next);
                    }
                    if out.first().is_some_and(String::is_empty) {
                        break;
                    }
                }
            }
            (serde_json::Value::Array(a), serde_json::Value::Array(b)) if a.len() == b.len() => {
                for (index, (a, b)) in a.iter().zip(b).enumerate() {
                    paths(a, b, &format!("{path}/{index}"), out, bytes);
                    if out.first().is_some_and(String::is_empty) {
                        break;
                    }
                }
            }
            _ => {
                *bytes += path.len();
                out.push(path.into());
            }
        }
    }
    let mut changed = Vec::new();
    match (serde_json::to_value(before), serde_json::to_value(after)) {
        (Ok(before), Ok(after)) => paths(&before, &after, "", &mut changed, &mut 0),
        _ => changed.push(String::new()),
    }
    if changed.len() > 256 || changed.iter().map(String::len).sum::<usize>() > 16_384 {
        changed = vec![String::new()];
    }
    let names: std::collections::BTreeSet<_> = operations
        .iter()
        .map(crate::orchestration::policy::operation_name)
        .collect();
    serde_json::json!({"operations":names,"paths":changed})
}

fn state_delta(
    tool_name: &str,
    before: Option<&Document>,
    after: &Document,
    revision: TimelineRevision,
) -> String {
    let counts = |document: &Document| {
        (
            document.tracks.len(),
            document
                .tracks
                .iter()
                .map(|track| track.clips.len())
                .sum::<usize>(),
            document.media_pool.len(),
        )
    };
    let (after_tracks, after_clips, after_assets) = counts(after);
    if let Some(before) = before {
        let (before_tracks, before_clips, before_assets) = counts(before);
        format!(
            "applied {tool_name}; timeline_revision={revision}; tracks {before_tracks}->{after_tracks}, clips {before_clips}->{after_clips}, assets {before_assets}->{after_assets}, duration {}f->{}f",
            before.duration.0, after.duration.0
        )
    } else {
        format!(
            "applied {tool_name}; timeline_revision={revision}; tracks={after_tracks}, clips={after_clips}, assets={after_assets}, duration={}f",
            after.duration.0
        )
    }
}

/// IN1 §8 rule 5: mirror one `AgentEvent::Cost` into an incident's telemetry.
///
/// The internal registry's half of the R25 sextuple: tool count and the
/// serialized, input-schema and description bytes of every generated mutator
/// and inspector — the numbers each endpoint pin site asserts beside the
/// served quad (MO2 R25/R30).
///
/// # Errors
///
/// Returns a schema error when operation tool generation fails.
pub fn capability_tool_metrics() -> Result<ToolSurfaceMetrics, SchemaError> {
    KinewrightMcp::capability_tools().map(|tools| ToolSurfaceMetrics::measure(&tools))
}

/// The six token categories are the same six the event reports, each
/// `Option`-wrapped here because IN1 records no session: a category nobody
/// reported stays honestly absent rather than silently zero. They are *not* a
/// one-for-one mirror of the event's types — `input_tokens` and
/// `output_tokens` are plain `u64` on the event and `Option<u64>` on the
/// telemetry — and `cost_usd` is stored as **millionths of a dollar**, because
/// core carries no `f64` in a stored record and because a dollar figure is a
/// currency amount rather than a measurement.
///
/// The one write path into an [`kinewright_core::Incident`]'s telemetry is
/// `IncidentLog::telemetry_mut`, so a caller reaches this function with the
/// `&mut` that accessor hands out and cannot reach any other field of the
/// record.
///
/// Any other [`AgentEvent`] leaves the telemetry untouched.
pub fn mirror_agent_cost(telemetry: &mut IncidentTelemetry, event: &AgentEvent) {
    let AgentEvent::Cost {
        input_tokens,
        cached_input_tokens,
        cache_creation_input_tokens,
        output_tokens,
        reasoning_output_tokens,
        cost_usd,
    } = event
    else {
        return;
    };
    telemetry.input_tokens = Some(*input_tokens);
    telemetry.cached_input_tokens = *cached_input_tokens;
    telemetry.cache_creation_input_tokens = *cache_creation_input_tokens;
    telemetry.output_tokens = Some(*output_tokens);
    telemetry.reasoning_output_tokens = *reasoning_output_tokens;
    telemetry.cost_usd_millionths = cost_usd.and_then(dollars_to_millionths);
}

/// A reported dollar cost as whole millionths, or `None` when the provider
/// reported something no `i64` can hold.
///
/// The cast is bounded by the finite-range test immediately above it, which is
/// why the truncation lint is allowed here and nowhere else.
#[allow(clippy::cast_possible_truncation)]
fn dollars_to_millionths(cost_usd: f64) -> Option<i64> {
    let millionths = (cost_usd * 1_000_000.0).round();
    if millionths.is_finite() && millionths.abs() < 9.0e18 {
        Some(millionths as i64)
    } else {
        None
    }
}

/// IN1 §6.2 rule 9: the exact serialised size of the **largest** fixture
/// incident, the untagged-`WebM` one, asserted with `assert_eq!`.
///
/// **Unmoved by `IN1b`** (§3.11 rule 41): the Part A incident serialises byte
/// for byte as it did at `d4ed8eb`, because `IncidentEvidence`'s `rename_all`,
/// its `SourceColor` variant's name and both field names, `IncidentCode`'s
/// hand-written `Serialize` and the colour rows' `Blocks` severity are all
/// unchanged.
///
/// A budget with slack is not a budget. This is the shape every other M36 pin
/// in this repository uses and the only shape that fails the day a field is
/// added to [`kinewright_core::Incident`].
///
/// The named fixture is `in1_untagged_vp9.webm`'s incident, and the reason it
/// is the largest of the four is measured rather than argued: probe-2 §T2.1
/// measured the two untagged incidents at 1 269 B (MP4) and 1 276 B (`WebM`) on
/// the draft's shape, and the whole 7 B difference is
/// `evidence.probed.provenance` — `"stream_metadata"` (15 B) against
/// `"inferred"` (8 B). Their `observed` and `allowed` are equal.
pub const IN1_INCIDENT_SERIALIZED_BYTES: usize = 819;

/// IN2 §4.2 rule 11: the ceiling every incident this policy table can produce
/// stays under, asserted `<=` over all **74** codes across all **eight**
/// subject shapes, **two** probes, {no proposal, a proposal at the cap},
/// four state-and-telemetry shapes and `IN2B` §10 rule 5's
/// {no name, a name at the cap} — **18 944** measurements.
///
/// **Moved from 2 048 to 4 096, and the cause is the proposal alone.** The
/// worst shape without either new telemetry field already measures over 2 048,
/// so the two optional telemetry keys are not what forced it; a recorded
/// [`kinewright_core::IncidentProposal`] with both of its 240 B strings at the
/// cap is. `IN1_INCIDENT_SERIALIZED_BYTES` does **not** move with it: the
/// pinned fixture incident is `Open`, carries no proposal and no filled
/// telemetry, and every field IN2 adds carries a `skip_serializing_if`, so its
/// serialisation is byte-identical.
///
/// **The pin is the loop, not a remembered number** (IN2 probe-2
/// disagreement 4). `in2b_the_ceiling_holds_with_names_saturated_and_819_unmoved`
/// in this file's test module measures the whole product and asserts its
/// own worst against this constant and the `worst > CEILING / 2` divisor;
/// it asserts no intermediate byte figure, because the figure is a
/// measurement over chosen realistic inputs and `observed` is not bounded
/// by the type system (`IN1b` §3.11 rule 44). Core's
/// `in2b_the_ceiling_holds_with_names_saturated_and_819_unmoved_on_every_subject_shape`
/// is the twin, over the same product.
///
/// **The divisor proves the ceiling is load-bearing** (`IN2B` §0.5 E-B6
/// corrects the earlier reading, which had the failure mode backwards).
/// The live constraint is `serialised ≤ 4 096`, asserted `<=` over the
/// whole product; `worst > CEILING / 2` fails when the measured worst
/// *shrinks* below half the ceiling — one more optional string on
/// [`kinewright_core::Incident`] moves the ceiling assertion, never the
/// divisor. Measured on this tree: worst 2 539 B, **1 557 B** of
/// headroom under the ceiling and **491 B** of margin over half; the
/// printed `IN2_CEILING` line is what a reader re-reads when the worst
/// moves.
pub const IN1_INCIDENT_SERIALIZED_CEILING_BYTES: usize = 4_096;

/// IN1 §6.2 rule 11: the one sentence that stops a model inventing a second
/// round trip, in the voice of the existing `search_capabilities` and
/// `get_capability` responses.
const IN1_INCIDENTS_NEXT: &str = "Apply a recovery through prepare_edit_plan and commit_edit_plan, then record the outcome with resolve_incident at the same revision.";

/// IN2 §4.1 rule 4: the one sentence that stops a session inventing a second
/// round trip after it has proposed, in the voice of [`IN1_INCIDENTS_NEXT`].
const IN2_PROPOSAL_NEXT: &str = "The proposal is recorded and a person will approve or reject it; stop here rather than editing the branch again or recording an outcome.";

/// One typed `resolve_incident` refusal in the CC1/CC2
/// `code`/`field`/`observed`/`allowed`/`recovery_action` shape
/// (IN1 §6.3 rule 19).
///
/// The three codes IN1 adds to the agent-facing set are exactly
/// `incident_not_found`, `incident_not_applied` and `incident_not_reverted`.
fn incident_error(
    code: &str,
    message: &str,
    field: &str,
    observed: &str,
    allowed: &str,
    recovery_action: &str,
) -> CallToolResult {
    capability_incident_error(
        "resolve_incident",
        code,
        message,
        field,
        observed,
        allowed,
        recovery_action,
    )
}

/// One typed `propose_fix` refusal in the same shape (IN2 §4.1 rule 6).
fn propose_fix_error(
    code: &str,
    message: &str,
    field: &str,
    observed: &str,
    allowed: &str,
    recovery_action: &str,
) -> CallToolResult {
    capability_incident_error(
        "propose_fix",
        code,
        message,
        field,
        observed,
        allowed,
        recovery_action,
    )
}

/// Core's [`RecordProposalError`] as one of `propose_fix`'s six refusals.
///
/// The three variants map one-to-one onto codes 1, 2 and 6, which is why core
/// returns a typed error rather than a `bool`: a handler that must answer
/// `incident_not_found`, `incident_not_investigating` and
/// `proposal_already_recorded` separately cannot do it from one `false`
/// (IN2 erratum A-R7).
fn record_proposal_refusal(error: RecordProposalError, id: IncidentId) -> CallToolResult {
    match error {
        RecordProposalError::NotFound => propose_fix_error(
            "incident_not_found",
            &format!("no incident {id} is open or resolved for this project"),
            "incident_id",
            &id.0.to_string(),
            "an incident id returned by get_incidents",
            "Call get_incidents and propose a fix for one of the ids it returns.",
        ),
        RecordProposalError::NotInvestigating => propose_fix_error(
            "incident_not_investigating",
            &format!("incident {id} is not under investigation"),
            "incident_id",
            "an incident that is not investigating",
            "an incident whose state is investigating",
            "The person or the application resolved this incident already; stop and explain what you found.",
        ),
        RecordProposalError::AlreadyRecorded => propose_fix_error(
            "proposal_already_recorded",
            &format!("incident {id} already carries a proposal"),
            "incident_id",
            &id.0.to_string(),
            "an incident with no proposal recorded against it",
            "The person has a proposal to approve or reject already; stop rather than replacing it.",
        ),
    }
}

/// The shared body of the two, so the six-field shape lives in one place and
/// `resolve_incident`'s own refusal text is byte-identical to Part A's.
///
/// Seven arguments because the refusal shape IN1 §6.3 rule 19 fixed has six
/// fields and this serves two capabilities: collapsing them into a struct
/// would add a type whose only purpose is to be destructured one line later,
/// at every one of the call sites this exists to keep identical.
#[allow(clippy::too_many_arguments)]
fn capability_incident_error(
    capability: &str,
    code: &str,
    message: &str,
    field: &str,
    observed: &str,
    allowed: &str,
    recovery_action: &str,
) -> CallToolResult {
    error_structured(
        format!("{capability} rejected: {message}"),
        serde_json::json!({
            "code": code,
            "field": field,
            "observed": observed,
            "allowed": allowed,
            "recovery_action": recovery_action,
        }),
    )
}

/// One line per operation: the capability name a reader can look up, and the
/// operation's own subject as the incident log spells it (IN2 §4.3 rule 14).
///
/// The same rendering `IncidentProposal.summary` carries on the wire and the
/// card renders, so the two cannot disagree. **This function caps nothing**:
/// its only caller refuses more than `INVESTIGATOR_MAX_PROPOSAL_OPERATIONS`
/// operations first (`proposal_too_large`) and truncates the result to 240
/// bytes of JSON after, so the bound is upstream and downstream of here and
/// not inside it.
fn proposal_summary(operations: &[Operation]) -> String {
    operations
        .iter()
        .map(|operation| {
            format!(
                "{} {}",
                operation_tool_name(operation),
                serde_json::to_string(&operation.incident_subject()).unwrap_or_default()
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The wire spelling of a colour provenance, so a refusal quotes the same
/// string the document serialises rather than a second Rust-shaped rendering.
fn color_provenance_label(provenance: &ColorProvenance) -> String {
    serde_json::to_value(provenance)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_else(|| "unserializable".to_owned())
}

/// IN1 §6.3 rule 16 and `IN1b` §6.1 rule 2: verify the document actually
/// matches the claimed outcome, **per code**.
///
/// Returns the typed refusal when it does not, and `None` when the claim
/// holds. `explained` carries no document check, because nothing was applied.
///
/// After Part B there are 74 codes and seven subject shapes, and exactly one
/// code group has a claim this capability can check against the document the
/// caller resolved at: a source-colour incident on an asset subject, whose
/// evidence carries the probed description the revert restores. Every other
/// code records an outcome against work the document does not show — an export
/// that failed, a panel that refused, a project that would not save — so there
/// is nothing to verify and a refusal would be a guess (IN1 §6.3 rule 18).
///
/// This is why Part B adds **no** refusal code: `incident_not_found`,
/// `incident_not_applied` and `incident_not_reverted` are still the three, and
/// the two outcome codes are still reachable only from the colour arm.
///
/// **One Part A refusal becomes a record, by construction of the match above
/// (erratum `IN1b`-D-R65).** Part A checked the subject first, then looked the
/// asset up in the media pool — refusing *"asset N is no longer in the media
/// pool"* — and only then read `probed()`. Hoisting `probed()` into the match
/// key means a **source-colour-coded incident whose evidence carries no probed
/// description** falls to the `_` arm before that lookup and is recorded rather
/// than refused. That pair is reachable, not hypothetical: the
/// `MediaError::SourceColor(inner)` arm of `IncidentObservation::from_media_error`
/// builds a `SourceColor` code with `IncidentEvidence::MediaError` evidence. It
/// is accepted because the refusal it drops was about the **asset**, not about
/// the claim: with no probed description there is nothing to compare the asset
/// against, so neither `applied` nor `reverted` can be checked even when the
/// asset is present, and refusing only the departed-asset half would refuse on
/// a fact the incident cannot act on. §6.1 rule 2's printed match is exactly
/// what is implemented.
fn verify_claimed_outcome(
    incident: &Incident,
    document: &Document,
    outcome: ResolveIncidentOutcome,
) -> Option<CallToolResult> {
    if matches!(outcome, ResolveIncidentOutcome::Explained) {
        return None;
    }
    match (incident.code, incident.subject, incident.evidence.probed()) {
        // The one code with something to verify: the asset must carry the
        // assumption (applied) or the probed bytes (reverted).
        (
            kinewright_core::IncidentCode::SourceColor(_),
            kinewright_core::IncidentSubject::Asset(asset_id),
            Some(probed),
        ) => verify_source_colour_outcome(document, outcome, asset_id, probed),
        // Every other code, and a source-colour incident whose subject or
        // evidence is not the asset-scoped pair the check needs.
        _ => None,
    }
}

/// The asset-scoped source-colour half of [`verify_claimed_outcome`].
///
/// Split out rather than inlined so the code match above reads as the rule it
/// implements. `IN1b` §6.1 rule 2 prints this call with the incident as its
/// first argument; nothing in the body reads it — the code, the subject and the
/// probed description are already destructured by the caller — and an unused
/// parameter is a `-D warnings` build error, so it is not taken (erratum
/// `IN1b`-D-R60).
fn verify_source_colour_outcome(
    document: &Document,
    outcome: ResolveIncidentOutcome,
    asset_id: AssetId,
    probed: &kinewright_core::ColorDescription,
) -> Option<CallToolResult> {
    let code = match outcome {
        ResolveIncidentOutcome::Applied => "incident_not_applied",
        ResolveIncidentOutcome::Reverted => "incident_not_reverted",
        ResolveIncidentOutcome::Explained => unreachable!("explained returned above"),
    };
    let Some(asset) = document
        .media_pool
        .iter()
        .find(|asset| asset.id == asset_id)
    else {
        return Some(incident_error(
            code,
            &format!("asset {asset_id} is no longer in the media pool"),
            "asset",
            &asset_id.to_string(),
            "an asset that is still in the media pool",
            "Call get_timeline_state, then resolve the incident against an asset the project still holds.",
        ));
    };
    match outcome {
        // The caller applied the recovery: the asset must now carry the
        // agent's assumption and must remember what it replaced.
        ResolveIncidentOutcome::Applied => {
            if asset.color_description.provenance == ColorProvenance::AgentAssumption
                && asset.assumed_from.is_some()
            {
                return None;
            }
            Some(incident_error(
                code,
                &format!("asset {asset_id} does not carry the incident's recovery"),
                "color_description",
                &format!(
                    "provenance={}, assumed_from={}",
                    color_provenance_label(&asset.color_description.provenance),
                    if asset.assumed_from.is_some() {
                        "present"
                    } else {
                        "absent"
                    }
                ),
                "provenance=agent_assumption with assumed_from present",
                "Apply the incident's recovery through prepare_edit_plan and commit_edit_plan, then resolve it as applied at the same revision.",
            ))
        }
        // The caller reverted it: the probed bytes must be back, provenance
        // included, and nothing may be left to revert.
        ResolveIncidentOutcome::Reverted => {
            if asset.assumed_from.is_none() && asset.color_description == *probed {
                return None;
            }
            Some(incident_error(
                code,
                &format!("asset {asset_id} does not carry the incident's probed description"),
                "color_description",
                &format!(
                    "provenance={}, assumed_from={}",
                    color_provenance_label(&asset.color_description.provenance),
                    if asset.assumed_from.is_some() {
                        "present"
                    } else {
                        "absent"
                    }
                ),
                "the incident's evidence.probed description with assumed_from cleared",
                "Send the asset's assumed_from description back through prepare_edit_plan and commit_edit_plan, then resolve it as reverted at the same revision.",
            ))
        }
        ResolveIncidentOutcome::Explained => unreachable!("explained returned above"),
    }
}

fn revision_conflict_text(expected: TimelineRevision, actual: TimelineRevision) -> CallToolResult {
    error_text(format!(
        "timeline revision conflict: expected {expected}, actual {actual}; call get_timeline_state and re-plan against the current revision"
    ))
}

fn validated_timeline_range(
    document: &Document,
    requested: Option<TranscriptRangeArgs>,
    label: &str,
) -> Result<std::ops::Range<TimeCode>, McpError> {
    let range = requested.map_or(TimeCode::ZERO..document.duration, |range| {
        range.start..range.end
    });
    if range.start < TimeCode::ZERO || range.end <= range.start || range.end > document.duration {
        return Err(McpError::invalid_params(
            format!(
                "{label} range {}..{} is outside project range 0..{}",
                range.start.0, range.end.0, document.duration.0
            ),
            None,
        ));
    }
    Ok(range)
}

// The validated 0..=100 percentage is intentionally rounded to integer basis points.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn confidence_to_basis_points(confidence: f64) -> Result<u16, String> {
    percentage_to_basis_points(confidence, "min_confidence")
}

// The validated 0..=100 percentage is intentionally rounded to integer basis points.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn percentage_to_basis_points(value: f64, field: &str) -> Result<u16, String> {
    if !value.is_finite() || !(0.0..=100.0).contains(&value) {
        return Err(format!("{field} must be between 0 and 100 percent"));
    }
    Ok((value * 100.0).round() as u16)
}

/// The plan-level twin of [`KinewrightMcp::confirmation_description`], widened
/// to all **seven** destructive variants (IN2 §6 rule 5).
///
/// **The clip-and-track clause is always emitted, and that is a decision.** A
/// plan that removes only a bin therefore reads, verbatim:
///
/// > `"Plan removes 0 clips and 0 tracks, and 1 bin - approve?"`
///
/// A second sentence shape for the no-clip-no-track case would make the pinned
/// sentence one of two branches, which is a worse property than one slightly
/// wooden sentence that is always the same shape — and the sentence a person
/// reads is still true. The pinned clip-and-track sentence is emitted
/// unchanged (IN2 §6 rule 6).
fn plan_confirmation_description(document: &Document, operations: &[Operation]) -> Option<String> {
    let (removed_clips, removed_tracks, extras) = plan_removal_counts(document, operations)?;
    if removed_clips == 0 && removed_tracks == 0 && extras.iter().all(|(count, _, _)| *count == 0) {
        return None;
    }
    let mut description = format!(
        "Plan removes {removed_clips} {} and {removed_tracks} {}",
        if removed_clips == 1 { "clip" } else { "clips" },
        if removed_tracks == 1 {
            "track"
        } else {
            "tracks"
        },
    );
    for (count, singular, plural) in extras {
        if count > 0 {
            let _ = write!(
                description,
                ", and {count} {}",
                if count == 1 { singular } else { plural }
            );
        }
    }
    description.push_str(" - approve?");
    Some(description)
}

/// One removable kind's count and its singular and plural nouns, for the four
/// kinds IN2 §6 rule 5 adds beside clips and tracks.
type PlanRemovalExtras = [(usize, &'static str, &'static str); 4];

/// What `operations` would remove from `document`, replayed operation by
/// operation so each count is taken against the document as it stands at that
/// point in the plan.
///
/// `None` when the plan does not apply, which is the caller's "raise nothing"
/// answer: a plan that cannot land cannot destroy anything.
fn plan_removal_counts(
    document: &Document,
    operations: &[Operation],
) -> Option<(usize, usize, PlanRemovalExtras)> {
    let mut candidate = document.clone();
    let mut removed_clips = 0_usize;
    let mut removed_tracks = 0_usize;
    let mut removed_bins = 0_usize;
    let mut removed_string_outs = 0_usize;
    let mut removed_sync_groups = 0_usize;
    let mut removed_buses = 0_usize;
    for operation in operations {
        match operation {
            Operation::DeleteClip { clip } | Operation::RippleDeleteClip { clip }
                if candidate.clip(*clip).is_some() =>
            {
                removed_clips = removed_clips.saturating_add(1);
            }
            Operation::RemoveTrack { track } => {
                let existing = candidate
                    .tracks
                    .iter()
                    .find(|candidate| candidate.id == *track)?;
                if !existing.clips.is_empty() {
                    removed_tracks = removed_tracks.saturating_add(1);
                    removed_clips = removed_clips.saturating_add(existing.clips.len());
                }
            }
            Operation::RemoveBin { bin }
                if candidate.catalog.bins.iter().any(|entry| entry.id == *bin) =>
            {
                removed_bins = removed_bins.saturating_add(1);
            }
            Operation::RemoveStringOut { string_out }
                if candidate
                    .catalog
                    .string_outs
                    .iter()
                    .any(|entry| entry.id == *string_out) =>
            {
                removed_string_outs = removed_string_outs.saturating_add(1);
            }
            Operation::RemoveSyncGroup { sync_group }
                if candidate
                    .catalog
                    .sync_groups
                    .iter()
                    .any(|entry| entry.id == *sync_group) =>
            {
                removed_sync_groups = removed_sync_groups.saturating_add(1);
            }
            Operation::RemoveAudioBus { bus }
                if candidate
                    .audio_mix
                    .buses
                    .iter()
                    .any(|entry| entry.id == *bus) =>
            {
                removed_buses = removed_buses.saturating_add(1);
            }
            // The same guard the per-operation gate carries (IN2 §6 rule 3).
            // Every arm above is guarded on the subject still existing, so a
            // destructive operation whose subject is already gone falls
            // through legitimately and is not counted; what this asserts is
            // that no destructive **variant** is unknown to this match.
            other => debug_assert!(
                !crate::runtime::is_destructive_operation(other)
                    || matches!(
                        other,
                        Operation::DeleteClip { .. }
                            | Operation::RippleDeleteClip { .. }
                            | Operation::RemoveTrack { .. }
                            | Operation::RemoveBin { .. }
                            | Operation::RemoveStringOut { .. }
                            | Operation::RemoveSyncGroup { .. }
                            | Operation::RemoveAudioBus { .. }
                    ),
                "{other:?} is destructive but this plan gate does not count it (IN2 §6 rule 3)"
            ),
        }
        if operation.apply(&mut candidate).is_err() {
            return None;
        }
    }
    Some((
        removed_clips,
        removed_tracks,
        [
            (removed_bins, "bin", "bins"),
            (removed_string_outs, "string-out", "string-outs"),
            (removed_sync_groups, "sync group", "sync groups"),
            (removed_buses, "audio bus", "audio buses"),
        ],
    ))
}

fn render_plan_outcomes(
    operations: &[Operation],
    error: Option<&kinewright_core::BatchError>,
    summary: Option<String>,
) -> String {
    let failed = match error {
        Some(kinewright_core::BatchError::OperationFailed { op_number, .. }) => Some(*op_number),
        _ => None,
    };
    let mut output = String::new();
    if error.is_none() && operations.len() > 8 {
        let mut counts = BTreeMap::new();
        for operation in operations {
            *counts
                .entry(operation_tool_name(operation))
                .or_insert(0_usize) += 1;
        }
        let breakdown = counts
            .into_iter()
            .map(|(name, count)| format!("{name}={count}"))
            .collect::<Vec<_>>()
            .join(",");
        let _ = writeln!(
            output,
            "applied {} operations atomically ({breakdown})",
            operations.len()
        );
    } else {
        for (index, operation) in operations.iter().enumerate() {
            let number = index + 1;
            let outcome = match (error, failed) {
                (None, _) => "applied".to_owned(),
                (Some(kinewright_core::BatchError::Empty), _) => "not run: empty plan".to_owned(),
                (
                    Some(kinewright_core::BatchError::OperationFailed { error, .. }),
                    Some(failed),
                ) if number == failed => {
                    format!("rejected: {error}")
                }
                (Some(_), Some(failed)) if number < failed => "rolled back".to_owned(),
                _ => "not run".to_owned(),
            };
            let _ = writeln!(
                output,
                "op {number} {}: {outcome}",
                operation_tool_name(operation)
            );
        }
    }
    if let Some(error) = error {
        let _ = writeln!(output, "plan rejected atomically: {error}");
    }
    if let Some(summary) = summary {
        let _ = writeln!(output, "{summary}");
    }
    if output.ends_with('\n') {
        output.pop();
    }
    output
}

#[cfg(test)]
mod tests {
    include!("dialogue_tools_tests.rs");
    include!("dialogue_measurement_tests.rs");
    include!("dialogue_rehearsal_tests.rs");
    use super::*;
    #[test]
    fn dq1_word_search_normalises_model_spelling() {
        assert!(transcript_word_matches("Um,", "UM"));
        assert!(transcript_word_matches("we’re", "WE'RE,"));
        assert!(transcript_word_matches("42,", "42"));
        assert!(!transcript_word_matches("Um,", "..."));
        assert!(!transcript_word_matches("control", "remote"));
    }

    use kinewright_core::{
        AssetBeats, AssetId, AssetSceneChanges, AssetTranscript, AudioChannelClipping,
        AudioClipping, AudioQcMeasurements, AudioQcProvenance, AudioQcReport, AudioQcRequest,
        BeatMarker, Clip, ColorBitDepth, ColorDescription, ColorMatrix, ColorPrimaries,
        ColorProvenance, ColorRange, ColorTransfer, ColorWhitePoint, Marker, MarkerId, MediaAsset,
        MediaAvailabilityKind, MediaAvailabilityStatus, MediaCacheClearResult, MediaCacheFamily,
        MediaCacheInventory, MediaError, MediaEvent, MediaKind, MediaSourceFingerprint,
        MixLevelReport, MonitorProof, MonitorProofMetadata, ParamValue, Rational, RgbaImage,
        STREAMING_PLATFORM_TARGET, SceneChange, SceneStatus, SilenceSpan, SilenceStatus,
        TimelineSceneChange, TimelineSilenceSpan, Title, Track, TrackId, TrackKind, TrackLevels,
        TrackMix, TranscriptWord, VisualAssetResult, audio_qc_exceptions, audio_qc_technical_pass,
    };
    use kinewright_core::{
        AudioChain, ColorSourceError, IncidentEvidence, IncidentObservation, IncidentState,
        IncidentSubject, Observed, POLICY, SourceColorIncident,
    };
    use kinewright_core::{
        AudioRepairProvenance, AudioRepairReport, AudioRepairRequest, MixNoiseProfileRequest,
        MixWindowLevelReport, MixWindowRequest, NoiseProfileReport,
    };
    use serde_json::json;
    use std::{
        path::Path,
        sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
        time::Instant,
    };

    #[test]
    fn history_capacity_ordinary_mcp_single_plan_and_lut_refuse_before_ack() {
        let (core, playback, analysis) = fixture();
        let core = Core::for_test_with_bounds(
            core.baseline_document().unwrap(),
            kinewright_core::undo::RoleBounds {
                operation_bytes: 1,
                ..kinewright_project::operation_history::Role::Ordinary.bounds()
            },
        )
        .unwrap();
        let service = KinewrightMcp::new(
            core.clone(),
            playback,
            analysis,
            ConfirmationBroker::default(),
        );
        let before = core.export_history().unwrap();
        let (revision, _) = service.snapshot().unwrap();
        let operation = Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked: false,
        };
        let single = service.apply_operation("set_track_sync_lock", revision, operation.clone());
        let plan = service
            .apply_edit_plan(revision, std::slice::from_ref(&operation))
            .unwrap();
        let lut = service
            .apply_lut_batch("history_capacity", revision, &[operation])
            .unwrap()
            .unwrap_err();
        for reply in [single, plan, lut] {
            assert_eq!(reply.is_error, Some(true));
            assert!(
                reply.content[0]
                    .as_text()
                    .unwrap()
                    .text
                    .contains("history_capacity")
            );
        }
        assert_eq!(
            core.export_history().unwrap(),
            before,
            "ALL_MCP_MUTATION_FUNNELS_REFUSE_BEFORE_ACK"
        );
        assert_eq!(service.snapshot().unwrap().0, revision);
    }

    #[derive(Default)]
    struct NoopMedia {
        _exit_drop: ExitDrop,
        probe_asset: Option<MediaAsset>,
        probe_paths: Mutex<Vec<PathBuf>>,
        cache_inventory: Option<MediaCacheInventory>,
        clear_cache_result: Option<MediaCacheClearResult>,
        availability_by_asset: BTreeMap<AssetId, MediaAvailabilityStatus>,
        availability_override: Option<Arc<Mutex<BTreeMap<AssetId, MediaAvailabilityStatus>>>>,
        transcript: Option<Arc<AssetTranscript>>,
        beat_statuses: BTreeMap<AssetId, BeatStatus>,
        scene_statuses: BTreeMap<AssetId, SceneStatus>,
        timeline_beats: Vec<TimelineBeat>,
        timeline_beat_error: Option<String>,
        beat_requests: Mutex<Vec<AssetId>>,
        scene_requests: Mutex<Vec<AssetId>>,
        thumbnail_frames: BTreeMap<TimeCode, RgbaImage>,
        candidate_thumbnail_frames: BTreeMap<TimeCode, RgbaImage>,
        candidate_effect_id: Option<EffectId>,
        /// Distinguish the candidate document by a stored primary parameter
        /// value rather than by node identity, so a proposal that corrects an
        /// existing node in place is still recognised as the candidate.
        candidate_primary_exposure_milli_stops: Option<i64>,
        render_error: Option<String>,
        proof_error: Option<MediaError>,
        /// Render a *different* frame whenever a node in the document carries
        /// `bypass = 1`, so a bypass path that is not actually lossless can be
        /// exercised (CC4 §8).
        bypass_leaks_pixel: Option<u8>,
        /// CC5 §4.1: the coverage raster this double answers a matte proof
        /// with. `None` keeps the trait's real `NotImplemented` default, which
        /// is what the production engine still returns, so both branches of
        /// every CC5 agent path are exercised.
        matte_coverage: Option<RgbaImage>,
        /// AU3 §4.1: what this double answers `audio_qc` with. `None` keeps
        /// the trait's `NotImplemented` default.
        audio_qc: Option<AudioQcDouble>,
        /// AU4 §6.1: which assets this double reports as silence-Ready, so the
        /// ducking planner's readiness refusal has both branches.
        silence_ready: BTreeSet<AssetId>,
        /// AU4 §6.1: the project-frame silence spans the planner complements
        /// into spoken spans.
        timeline_silences: Vec<TimelineSilenceSpan>,
        timeline_words: Option<fn() -> Vec<TimelineTranscriptWord>>,
        /// AU4 §6.1 / §6.2: a scripted `Analysis::mix_levels`, so the two
        /// planners' measurement arms are pinned without a decoder.
        mix_levels: Option<MixLevelsDouble>,
        /// AU5 §4.5 rule 87: a scripted `Analysis::mix_window_levels`, so
        /// `plan_clip_fades`' rewritten measurement is pinned without a
        /// decoder. `None` keeps the trait's `NotImplemented` default.
        mix_window_levels: Option<MixWindowLevelsDouble>,
        /// AU5 §4.5 rule 87: a scripted `Analysis::mix_noise_profile`, for
        /// Part B's `plan_dialogue_repair`.
        mix_noise_profile: Option<MixNoiseProfileDouble>,
        /// AU5 §4.5 rule 87: a scripted `Analysis::audio_repair`, so
        /// `get_audio_repair`'s refusal texts and its envelope are pinned
        /// without a decoder.
        audio_repair: Option<AudioRepairDouble>,
    }

    #[derive(Default)]
    struct ExitDrop(Mutex<Option<Box<dyn FnOnce() + Send>>>);
    impl Drop for ExitDrop {
        fn drop(&mut self) {
            if let Some(hook) = self.0.get_mut().unwrap().take() {
                hook();
            }
        }
    }

    #[test]
    fn process_exit_server_drop_joins_its_backend() {
        use std::sync::{Condvar, atomic::AtomicBool};
        let gate = Arc::new((Mutex::new((false, false, false)), Condvar::new()));
        let closed = Arc::new(AtomicBool::new(false));
        let (backend_gate, backend_closed) = (Arc::clone(&gate), Arc::clone(&closed));
        let media = Arc::new(NoopMedia {
            _exit_drop: ExitDrop(Mutex::new(Some(Box::new(move || {
                let mut state = backend_gate.0.lock().unwrap();
                state.0 = true;
                backend_gate.1.notify_all();
                let (state, _) = backend_gate
                    .1
                    .wait_timeout_while(state, Duration::from_secs(10), |s| !s.1)
                    .unwrap();
                assert!(state.1, "EXIT_SERVER_BACKEND_RELEASE");
                backend_closed.store(true, AtomicOrdering::Release);
                backend_gate.1.notify_all();
            })))),
            ..Default::default()
        });
        let core = Core::for_test(Document::default()).unwrap();
        let mut server = McpServer::start_isolated(core, media.clone(), media).unwrap();
        server.request_shutdown();
        let (state, _) = gate
            .1
            .wait_timeout_while(gate.0.lock().unwrap(), Duration::from_secs(10), |s| !s.0)
            .unwrap();
        assert!(state.0, "EXIT_SERVER_BACKEND_ENTERED");
        drop(state);
        let before_return = std::thread::scope(|scope| {
            let controller = scope.spawn(|| {
                let (mut state, _) = gate
                    .1
                    .wait_timeout_while(gate.0.lock().unwrap(), Duration::from_secs(1), |s| !s.2)
                    .unwrap();
                state.1 = true;
                gate.1.notify_all();
            });
            drop(server);
            let complete = closed.load(AtomicOrdering::Acquire);
            gate.0.lock().unwrap().2 = true;
            gate.1.notify_all();
            controller.join().unwrap();
            complete
        });
        assert!(before_return, "EXIT_SERVER_BACKEND_BEFORE_OWNER_RETURN");
    }

    /// AU3 §4.1: a scripted `Analysis::audio_qc`, so the agent's refusal
    /// texts and its envelope are pinned without a decoder.
    type AudioQcDouble =
        Box<dyn Fn(&AudioQcRequest) -> Result<AudioQcReport, MediaError> + Send + Sync>;

    /// AU4 §6.1 / §6.2: a scripted `Analysis::mix_levels`.
    type MixLevelsDouble = Box<
        dyn Fn(&Document, &MixLevelRequest) -> Result<MixLevelReport, MediaError> + Send + Sync,
    >;

    /// AU5 §3.8: a scripted `Analysis::mix_window_levels`.
    type MixWindowLevelsDouble = Box<
        dyn Fn(&Document, &MixWindowRequest) -> Result<MixWindowLevelReport, MediaError>
            + Send
            + Sync,
    >;

    /// AU5 §3.7: a scripted `Analysis::mix_noise_profile`.
    type MixNoiseProfileDouble = Box<
        dyn Fn(&Document, &MixNoiseProfileRequest) -> Result<NoiseProfileReport, MediaError>
            + Send
            + Sync,
    >;

    /// AU5 §3.9: a scripted `Analysis::audio_repair`.
    type AudioRepairDouble = Box<
        dyn Fn(&Document, &AudioRepairRequest) -> Result<AudioRepairReport, MediaError>
            + Send
            + Sync,
    >;

    impl Playback for NoopMedia {
        fn set_document(&self, _doc: Arc<Document>) {}

        fn request_frame(&self, _t: TimeCode) {}

        fn frames(&self) -> crossbeam_channel::Receiver<kinewright_core::PreviewFrame> {
            crossbeam_channel::never()
        }

        fn events(&self) -> crossbeam_channel::Receiver<MediaEvent> {
            crossbeam_channel::never()
        }

        fn play(&self, _from: TimeCode) {}

        fn pause(&self) {}

        fn seek(&self, _to: TimeCode) {}

        fn position(&self) -> TimeCode {
            TimeCode::ZERO
        }

        fn output_peaks(&self) -> [f32; 2] {
            [0.0; 2]
        }
    }

    impl Analysis for NoopMedia {
        fn probe(&self, path: &Path) -> Result<MediaAsset, MediaError> {
            self.probe_paths.lock().unwrap().push(path.to_path_buf());
            self.probe_asset
                .clone()
                .map_or(Err(MediaError::NotImplemented), |mut asset| {
                    asset.path = path.to_path_buf();
                    Ok(asset)
                })
        }

        fn media_availability(&self, asset: &MediaAsset) -> MediaAvailabilityStatus {
            if let Some(status) = self
                .availability_override
                .as_ref()
                .and_then(|statuses| statuses.lock().unwrap().get(&asset.id).cloned())
            {
                return status;
            }
            self.availability_by_asset
                .get(&asset.id)
                .cloned()
                .unwrap_or_else(|| MediaAvailabilityStatus {
                    kind: MediaAvailabilityKind::OnlineUnverified,
                    observed_fingerprint: None,
                    reason: Some("test backend does not inspect filesystem state".to_owned()),
                })
        }

        fn cache_inventory(&self) -> MediaCacheInventory {
            self.cache_inventory.clone().unwrap_or(MediaCacheInventory {
                families: Vec::new(),
            })
        }

        fn clear_cache(
            &self,
            family: MediaCacheFamily,
        ) -> Result<MediaCacheClearResult, MediaError> {
            if family == MediaCacheFamily::GeneratedProxy {
                return Err(MediaError::NotImplemented);
            }
            self.clear_cache_result
                .clone()
                .ok_or(MediaError::NotImplemented)
        }

        fn request_transcription(&self, _asset: MediaAsset) {}

        fn transcript_status(&self, asset: &MediaAsset) -> TranscriptStatus {
            self.transcript
                .as_ref()
                .map_or(TranscriptStatus::NotRequested, |transcript| {
                    if transcript.asset == asset.id {
                        TranscriptStatus::Ready(Arc::clone(transcript))
                    } else {
                        TranscriptStatus::NotRequested
                    }
                })
        }

        fn timeline_transcript(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
        ) -> Result<Vec<TimelineTranscriptWord>, MediaError> {
            Ok(self.timeline_words.map_or_else(Vec::new, |words| words()))
        }

        fn request_silence_detection(&self, _asset: MediaAsset) {}

        fn silence_status(&self, asset: &MediaAsset) -> SilenceStatus {
            if !matches!(asset.kind, MediaKind::Audio | MediaKind::AudioVideo) {
                return SilenceStatus::NoAudio;
            }
            if self.silence_ready.contains(&asset.id) {
                return SilenceStatus::Ready(Arc::new(AssetSilences {
                    asset: asset.id,
                    content_sha256: String::new(),
                    source_fps: asset.fps,
                    source_frames: asset.duration,
                    threshold_dbfs_hundredths: -3_500,
                    window_milliseconds: 10,
                    spans: Vec::new(),
                }));
            }
            SilenceStatus::NotRequested
        }

        fn timeline_silences(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
            _minimum_source_frames: TimeCode,
        ) -> Result<Vec<TimelineSilenceSpan>, MediaError> {
            Ok(self.timeline_silences.clone())
        }

        fn mix_levels(
            &self,
            document: &Document,
            request: &MixLevelRequest,
        ) -> Result<MixLevelReport, MediaError> {
            self.mix_levels
                .as_ref()
                .map_or(Err(MediaError::NotImplemented), |double| {
                    double(document, request)
                })
        }

        fn audio_qc(
            &self,
            _document: &Document,
            request: &AudioQcRequest,
        ) -> Result<AudioQcReport, MediaError> {
            self.audio_qc
                .as_ref()
                .map_or(Err(MediaError::NotImplemented), |double| double(request))
        }

        fn mix_window_levels(
            &self,
            document: &Document,
            request: &MixWindowRequest,
        ) -> Result<MixWindowLevelReport, MediaError> {
            self.mix_window_levels
                .as_ref()
                .map_or(Err(MediaError::NotImplemented), |double| {
                    double(document, request)
                })
        }

        fn mix_noise_profile(
            &self,
            document: &Document,
            request: &MixNoiseProfileRequest,
        ) -> Result<NoiseProfileReport, MediaError> {
            self.mix_noise_profile
                .as_ref()
                .map_or(Err(MediaError::NotImplemented), |double| {
                    double(document, request)
                })
        }

        fn audio_repair(
            &self,
            document: &Document,
            request: &AudioRepairRequest,
        ) -> Result<AudioRepairReport, MediaError> {
            self.audio_repair
                .as_ref()
                .map_or(Err(MediaError::NotImplemented), |double| {
                    double(document, request)
                })
        }

        fn request_scene_detection(&self, asset: MediaAsset) {
            self.scene_requests.lock().unwrap().push(asset.id);
        }

        fn scene_status(&self, asset: &MediaAsset) -> SceneStatus {
            self.scene_statuses
                .get(&asset.id)
                .cloned()
                .unwrap_or(SceneStatus::NotRequested)
        }

        fn timeline_scene_changes(
            &self,
            _document: &Document,
            _range: Option<std::ops::Range<TimeCode>>,
            _minimum_confidence_basis_points: u16,
        ) -> Result<Vec<TimelineSceneChange>, MediaError> {
            Ok(Vec::new())
        }

        fn request_beat_detection(&self, asset: MediaAsset) {
            self.beat_requests.lock().unwrap().push(asset.id);
        }

        fn beat_status(&self, asset: &MediaAsset) -> BeatStatus {
            self.beat_statuses
                .get(&asset.id)
                .cloned()
                .unwrap_or(BeatStatus::NotRequested)
        }

        fn timeline_beats(
            &self,
            _document: &Document,
            range: Option<std::ops::Range<TimeCode>>,
            minimum_strength_basis_points: u16,
        ) -> Result<Vec<TimelineBeat>, MediaError> {
            if let Some(error) = &self.timeline_beat_error {
                return Err(MediaError::Backend(error.clone()));
            }
            Ok(self
                .timeline_beats
                .iter()
                .copied()
                .filter(|beat| beat.strength_basis_points >= minimum_strength_basis_points)
                .filter(|beat| {
                    range.as_ref().is_none_or(|range| {
                        beat.project_frame >= range.start && beat.project_frame < range.end
                    })
                })
                .collect())
        }

        fn thumbnail_at(&self, _t: TimeCode, _max_w: u32) -> Result<RgbaImage, MediaError> {
            Err(MediaError::NotImplemented)
        }

        fn thumbnail_for_document(
            &self,
            document: Arc<Document>,
            t: TimeCode,
            _max_w: u32,
        ) -> Result<RgbaImage, MediaError> {
            if let Some(error) = &self.render_error {
                return Err(MediaError::Backend(error.clone()));
            }
            let candidate = document
                .tracks
                .iter()
                .flat_map(|track| track.clips.iter())
                .any(|clip| {
                    clip.effects.iter().any(|effect| {
                        effect.name == "primary_correction"
                            && self.candidate_effect_id.is_none_or(|id| effect.id == id)
                            && self
                                .candidate_primary_exposure_milli_stops
                                .is_none_or(|value| {
                                    effect.parameters.get("exposure_milli_stops")
                                        == Some(&ParamValue::Integer(value))
                                })
                    })
                });
            if candidate && let Some(image) = self.candidate_thumbnail_frames.get(&t) {
                return Ok(image.clone());
            }
            if let Some(pixel) = self.bypass_leaks_pixel
                && document
                    .tracks
                    .iter()
                    .flat_map(|track| track.clips.iter())
                    .any(|clip| {
                        clip.effects.iter().any(|effect| {
                            effect
                                .parameters
                                .get(kinewright_core::COLOR_NODE_BYPASS_PARAMETER)
                                == Some(&ParamValue::Integer(1))
                        })
                    })
            {
                return Ok(RgbaImage {
                    width: 2,
                    height: 2,
                    pixels: vec![pixel; 16],
                });
            }
            if let Some(image) = self.thumbnail_frames.get(&t) {
                return Ok(image.clone());
            }
            Ok(RgbaImage {
                width: 2,
                height: 2,
                pixels: vec![0; 16],
            })
        }

        fn matte_proof_for_document(
            &self,
            _document: Arc<Document>,
            _at: TimeCode,
            clip: ClipId,
            effect: EffectId,
        ) -> Result<kinewright_core::MatteProof, MediaError> {
            let Some(coverage) = self.matte_coverage.clone() else {
                return Err(MediaError::NotImplemented);
            };
            Ok(kinewright_core::MatteProof {
                metadata: kinewright_core::MatteProofMetadata {
                    render: MonitorProofMetadata::test_double(),
                    clip,
                    effect,
                    node_kind: "color_wheels".to_owned(),
                    coverage_encoding: kinewright_core::MATTE_COVERAGE_ENCODING.to_owned(),
                    coverage_scale: kinewright_core::MATTE_COVERAGE_SCALE,
                    raster_aspect_millionths: 1_777_778,
                    matte_enabled: true,
                    window_count: 1,
                    qualifier_enabled: false,
                },
                coverage,
            })
        }

        fn monitor_proof_for_document(
            &self,
            document: Arc<Document>,
            t: TimeCode,
        ) -> Result<MonitorProof, MediaError> {
            if let Some(error) = &self.proof_error {
                return Err(error.clone());
            }
            let image = self.thumbnail_for_document(Arc::clone(&document), t, u32::MAX)?;
            let (width, height) = document.resolution;
            if width == 0 || height == 0 {
                return Err(MediaError::Backend(
                    "test proof document has an empty raster".to_owned(),
                ));
            }
            let proof_image = if image.width == width && image.height == height {
                image
            } else {
                let Some(source) =
                    image::RgbaImage::from_raw(image.width, image.height, image.pixels)
                else {
                    return Err(MediaError::Backend(
                        "test proof image has invalid RGBA dimensions".to_owned(),
                    ));
                };
                let resized = image::imageops::resize(
                    &source,
                    width,
                    height,
                    image::imageops::FilterType::Nearest,
                );
                RgbaImage {
                    width,
                    height,
                    pixels: resized.into_raw(),
                }
            };
            Ok(MonitorProof {
                image: proof_image,
                metadata: MonitorProofMetadata::test_double(),
            })
        }

        fn request_waveform(&self, _asset: MediaAsset, _request_generation: u64) -> bool {
            false
        }

        fn request_thumbnail(
            &self,
            _asset: MediaAsset,
            _source_at: TimeCode,
            _max_width: u32,
            _request_generation: u64,
        ) -> bool {
            false
        }

        fn visual_asset_results(&self) -> crossbeam_channel::Receiver<VisualAssetResult> {
            crossbeam_channel::never()
        }
    }

    fn fixture() -> (Core, Arc<dyn Playback>, Arc<dyn Analysis>) {
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("fixture.mp4"),
            name: "fixture".to_owned(),
            duration: TimeCode(60),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Video,
            resolution: Some((320, 180)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let document = Document {
            investigator: None,
            imported_from: Vec::new(),
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: asset.id,
                    source_range: TimeCode::ZERO..TimeCode(60),
                    content: kinewright_core::ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                }],
            }],
            media_pool: vec![asset],
            markers: Vec::new(),
            fps: Rational::new(30, 1).unwrap(),
            resolution: (320, 180),
            duration: TimeCode(60),
            color_context: kinewright_core::ColorContext::default(),
            lut_assets: Vec::new(),
        };
        let media = Arc::new(NoopMedia::default());
        (Core::for_test(document).unwrap(), media.clone(), media)
    }

    fn verified_source_analysis() -> Arc<dyn Analysis> {
        Arc::new(NoopMedia {
            availability_by_asset: BTreeMap::from([(
                AssetId(1),
                MediaAvailabilityStatus {
                    kind: MediaAvailabilityKind::OnlineVerified,
                    observed_fingerprint: None,
                    reason: Some("verified source fixture".to_owned()),
                },
            )]),
            ..NoopMedia::default()
        })
    }

    fn source_program_service_with_second_video_track() -> KinewrightMcp {
        let (seed_core, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed_document)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed_document).clone();
        document.tracks.push(Track {
            id: TrackId(9),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![
                Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(99),
                    asset: AssetId(1),
                    source_range: TimeCode::ZERO..TimeCode(20),
                    content: kinewright_core::ClipContent::Media,
                    timeline_start: TimeCode(10),
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                },
                Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(98),
                    asset: AssetId(1),
                    source_range: TimeCode(20)..TimeCode(30),
                    content: kinewright_core::ClipContent::Media,
                    timeline_start: TimeCode(40),
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                },
            ],
        });
        KinewrightMcp::new(
            Core::for_test(document).unwrap(),
            playback,
            verified_source_analysis(),
            ConfirmationBroker::default(),
        )
    }

    fn source_program_av_service() -> KinewrightMcp {
        let (seed_core, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed_document)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed_document).clone();
        document.media_pool[0].kind = MediaKind::AudioVideo;
        document.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        });
        KinewrightMcp::new(
            Core::for_test(document).unwrap(),
            playback,
            verified_source_analysis(),
            ConfirmationBroker::default(),
        )
    }

    fn fingerprint(byte_len: u64, nibble: char) -> MediaSourceFingerprint {
        MediaSourceFingerprint {
            content_sha256: Some(std::iter::repeat_n(nibble, 64).collect()),
            byte_len: Some(byte_len),
        }
    }

    fn relink_probe_asset(source_fingerprint: MediaSourceFingerprint) -> MediaAsset {
        MediaAsset {
            remote_locator: None,
            id: AssetId(99),
            path: PathBuf::from("probe-placeholder.mp4"),
            name: "replacement".to_owned(),
            duration: TimeCode(60),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Video,
            resolution: Some((320, 180)),
            source_fingerprint,
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        }
    }

    fn relink_service(
        current_fingerprint: MediaSourceFingerprint,
        candidate_fingerprint: MediaSourceFingerprint,
    ) -> (KinewrightMcp, Core, Arc<NoopMedia>) {
        relink_service_with_probe(
            current_fingerprint,
            relink_probe_asset(candidate_fingerprint),
        )
    }

    fn relink_service_with_probe(
        current_fingerprint: MediaSourceFingerprint,
        probe_asset: MediaAsset,
    ) -> (KinewrightMcp, Core, Arc<NoopMedia>) {
        let (seed_core, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed_document)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed_document).clone();
        document.media_pool[0].source_fingerprint = current_fingerprint;
        let core = Core::for_test(document).unwrap();
        let media = Arc::new(NoopMedia {
            probe_asset: Some(probe_asset),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(
            core.clone(),
            playback,
            media.clone(),
            ConfirmationBroker::default(),
        );
        (service, core, media)
    }

    fn relink_request(
        expected_revision: u64,
        asset_id: u64,
        path: &str,
        allow_unverified_source: bool,
    ) -> CallToolRequestParams {
        CallToolRequestParams::new("relink_media").with_arguments(
            json!({
                "expected_revision": expected_revision,
                "asset_id": asset_id,
                "path": path,
                "allow_unverified_source": allow_unverified_source,
            })
            .as_object()
            .unwrap()
            .clone(),
        )
    }

    fn montage_analysis(status: BeatStatus) -> Arc<NoopMedia> {
        Arc::new(NoopMedia {
            beat_statuses: BTreeMap::from([(AssetId(9), status)]),
            timeline_beats: vec![TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode(30),
                project_frame: TimeCode(30),
                strength_basis_points: 9_000,
                estimated_bpm_milli: 120_000,
            }],
            ..NoopMedia::default()
        })
    }

    fn montage_fixture(status: BeatStatus) -> (Core, Arc<NoopMedia>) {
        let fps = Rational::new(30, 1).unwrap();
        let video_asset = |id| MediaAsset {
            remote_locator: None,
            id: AssetId(id),
            path: PathBuf::from(format!("montage-{id}.mp4")),
            name: format!("montage-{id}"),
            duration: TimeCode(180),
            fps,
            kind: MediaKind::Video,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let music = MediaAsset {
            remote_locator: None,
            id: AssetId(9),
            path: PathBuf::from("montage-music.mp4"),
            name: "montage music".to_owned(),
            duration: TimeCode(180),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let document = Document {
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![Clip {
                        enabled: true,
                        enabled_curve: None,
                        id: ClipId(90),
                        asset: music.id,
                        source_range: TimeCode::ZERO..TimeCode(120),
                        content: ClipContent::Media,
                        timeline_start: TimeCode::ZERO,
                        effects: Vec::new(),
                        transition_in: None,
                        link: None,
                        audio_gain_tenth_db: 0,
                        audio_fade_in_frames: TimeCode::ZERO,
                        audio_fade_out_frames: TimeCode::ZERO,
                        speed_percent: 100,
                        audio_gain_curve: None,
                        blend_mode: kinewright_core::BlendMode::Normal,
                    }],
                },
            ],
            media_pool: vec![video_asset(1), video_asset(2), music],
            fps,
            resolution: (1_920, 1_080),
            duration: TimeCode(120),
            ..Document::default()
        };
        let analysis = montage_analysis(status);
        (Core::for_test(document).unwrap(), analysis)
    }

    fn music_structure_fixture(
        status: BeatStatus,
        timeline_beats: Vec<TimelineBeat>,
    ) -> (Core, Arc<NoopMedia>) {
        let fps = Rational::new(30, 1).unwrap();
        let video = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("music-structure-video.mp4"),
            name: "music structure video".to_owned(),
            duration: TimeCode(120),
            fps,
            kind: MediaKind::Video,
            resolution: Some((1_920, 1_080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let music = MediaAsset {
            remote_locator: None,
            id: AssetId(9),
            path: PathBuf::from("music-structure-audio.wav"),
            name: "music structure audio".to_owned(),
            duration: TimeCode(120),
            fps,
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let media_clip = |id, asset, track_start| Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: AssetId(asset),
            source_range: TimeCode::ZERO..TimeCode(120),
            content: ClipContent::Media,
            timeline_start: TimeCode(track_start),
            effects: Vec::new(),
            transition_in: None,
            link: None,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
        };
        let document = Document {
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(1, 1, 0)],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![media_clip(90, 9, 0)],
                },
            ],
            media_pool: vec![video, music],
            fps,
            resolution: (1_920, 1_080),
            duration: TimeCode(120),
            ..Document::default()
        };
        let analysis = Arc::new(NoopMedia {
            beat_statuses: BTreeMap::from([(AssetId(9), status)]),
            timeline_beats,
            ..NoopMedia::default()
        });
        (Core::for_test(document).unwrap(), analysis)
    }

    fn end_anchored_music_fit_fixture() -> (Core, Arc<NoopMedia>) {
        let source_fps = Rational::new(30, 1).unwrap();
        let music = MediaAsset {
            remote_locator: None,
            id: AssetId(9),
            path: PathBuf::from("end-anchored-music.wav"),
            name: "end anchored music".to_owned(),
            duration: TimeCode(6_170),
            fps: source_fps,
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let document = Document {
            tracks: vec![Track {
                id: TrackId(2),
                kind: TrackKind::Audio,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            }],
            media_pool: vec![music],
            fps: Rational::new(25, 1).unwrap(),
            resolution: (1_920, 1_080),
            duration: TimeCode::ZERO,
            color_context: kinewright_core::ColorContext::default(),
            ..Document::default()
        };
        let analysis = Arc::new(NoopMedia {
            beat_statuses: BTreeMap::from([(
                AssetId(9),
                BeatStatus::Ready(Arc::new(AssetBeats {
                    asset: AssetId(9),
                    content_sha256: "end-anchored-music-test".to_owned(),
                    source_fps,
                    source_frames: TimeCode(6_170),
                    estimated_bpm_milli: 120_000,
                    beats: vec![
                        BeatMarker {
                            source_frame: TimeCode(5_160),
                            strength_basis_points: 5_638,
                        },
                        BeatMarker {
                            source_frame: TimeCode(5_161),
                            strength_basis_points: 10_000,
                        },
                    ],
                })),
            )]),
            ..NoopMedia::default()
        });
        (Core::for_test(document).unwrap(), analysis)
    }

    fn ready_music_structure_status() -> BeatStatus {
        BeatStatus::Ready(Arc::new(AssetBeats {
            asset: AssetId(9),
            content_sha256: "music-structure-test".to_owned(),
            source_fps: Rational::new(30, 1).unwrap(),
            source_frames: TimeCode(120),
            estimated_bpm_milli: 120_000,
            beats: vec![
                BeatMarker {
                    source_frame: TimeCode::ZERO,
                    strength_basis_points: 9_000,
                },
                BeatMarker {
                    source_frame: TimeCode(30),
                    strength_basis_points: 5_000,
                },
                BeatMarker {
                    source_frame: TimeCode(60),
                    strength_basis_points: 8_000,
                },
            ],
        }))
    }

    fn ready_montage_status() -> BeatStatus {
        BeatStatus::Ready(Arc::new(AssetBeats {
            asset: AssetId(9),
            content_sha256: "montage-test".to_owned(),
            source_fps: Rational::new(30, 1).unwrap(),
            source_frames: TimeCode(180),
            estimated_bpm_milli: 120_000,
            beats: vec![BeatMarker {
                source_frame: TimeCode(30),
                strength_basis_points: 9_000,
            }],
        }))
    }

    fn montage_plan_args() -> BeatMontagePlanArgs {
        BeatMontagePlanArgs {
            target_track_id: TrackId(1),
            music_asset_id: AssetId(9),
            timeline_range: TranscriptRangeArgs {
                start: TimeCode::ZERO,
                end: TimeCode(60),
            },
            selects: vec![
                BeatMontageSelectArgs {
                    asset_id: AssetId(1),
                    source_range: TranscriptRangeArgs {
                        start: TimeCode(10),
                        end: TimeCode(100),
                    },
                },
                BeatMontageSelectArgs {
                    asset_id: AssetId(2),
                    source_range: TranscriptRangeArgs {
                        start: TimeCode(20),
                        end: TimeCode(110),
                    },
                },
            ],
            cut_anchor_frames: None,
            anchor_repair: None,
            min_strength: None,
            minimum_shot_frames: None,
            maximum_shot_frames: None,
            cadence: None,
            mode: ThreePointMode::Overwrite,
        }
    }

    #[test]
    fn music_fit_schema_exposes_bounded_end_anchor_pair() {
        let tool = KinewrightMcp::capability_tools()
            .unwrap()
            .into_iter()
            .find(|tool| tool.name == "plan_music_fit")
            .expect("music fit capability is registered");
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .expect("music fit schema properties");

        for property in ["preferred_source_end", "maximum_end_drift_frames"] {
            assert!(properties.contains_key(property), "missing {property}");
        }
        assert!(
            tool.description
                .as_deref()
                .unwrap_or_default()
                .contains("fails closed")
        );
    }

    #[test]
    fn music_fit_end_anchor_returns_resolved_endpoint_evidence() {
        let (core, analysis) = end_anchored_music_fit_fixture();
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );

        let result = service
            .plan_music_fit(&MusicFitPlanArgs {
                track_id: TrackId(2),
                asset_id: AssetId(9),
                timeline_range: TranscriptRangeArgs {
                    start: TimeCode::ZERO,
                    end: TimeCode(700),
                },
                preferred_source_start: Some(TimeCode(5_161)),
                preferred_source_end: Some(TimeCode(6_000)),
                maximum_end_drift_frames: Some(TimeCode::ZERO),
                min_strength: Some(0.0),
                mode: ThreePointMode::Overwrite,
            })
            .unwrap();

        assert_eq!(result.is_error, Some(false));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["plan"]["strategy"], "end_anchored_straight_cut");
        assert_eq!(structured["plan"]["source_range"]["start"], 5_160);
        assert_eq!(structured["plan"]["source_range"]["end"], 6_000);
        assert_eq!(
            structured["plan"]["end_anchor"],
            json!({
                "target_source_end": 6_000,
                "resolved_source_end": 6_000,
                "signed_offset_frames": 0,
                "maximum_drift_frames": 0,
            })
        );
    }

    #[test]
    fn music_fit_requires_complete_and_nonnegative_end_anchor_arguments() {
        let (core, analysis) = end_anchored_music_fit_fixture();
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let base = || MusicFitPlanArgs {
            track_id: TrackId(2),
            asset_id: AssetId(9),
            timeline_range: TranscriptRangeArgs {
                start: TimeCode::ZERO,
                end: TimeCode(700),
            },
            preferred_source_start: Some(TimeCode(5_160)),
            preferred_source_end: Some(TimeCode(6_000)),
            maximum_end_drift_frames: Some(TimeCode::ZERO),
            min_strength: Some(0.0),
            mode: ThreePointMode::Overwrite,
        };

        let missing_drift = service
            .plan_music_fit(&MusicFitPlanArgs {
                maximum_end_drift_frames: None,
                ..base()
            })
            .unwrap();
        assert_eq!(missing_drift.is_error, Some(true));
        assert!(
            missing_drift.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("requires maximum_end_drift_frames")
        );

        let negative_drift = service
            .plan_music_fit(&MusicFitPlanArgs {
                maximum_end_drift_frames: Some(TimeCode(-1)),
                ..base()
            })
            .unwrap();
        assert_eq!(negative_drift.is_error, Some(true));
        assert!(
            negative_drift.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("maximum drift cannot be negative")
        );
    }

    struct CountingPlayback(AtomicUsize);

    impl Playback for CountingPlayback {
        fn set_document(&self, _doc: Arc<Document>) {
            self.0.fetch_add(1, AtomicOrdering::Relaxed);
        }

        fn request_frame(&self, _t: TimeCode) {}

        fn frames(&self) -> crossbeam_channel::Receiver<kinewright_core::PreviewFrame> {
            crossbeam_channel::never()
        }

        fn events(&self) -> crossbeam_channel::Receiver<MediaEvent> {
            crossbeam_channel::never()
        }

        fn play(&self, _from: TimeCode) {}

        fn pause(&self) {}

        fn seek(&self, _to: TimeCode) {}

        fn position(&self) -> TimeCode {
            TimeCode::ZERO
        }

        fn output_peaks(&self) -> [f32; 2] {
            [0.0; 2]
        }
    }

    #[test]
    fn isolated_handler_edits_and_renders_without_publishing_to_live_playback() {
        let (core, _, analysis) = fixture();
        let playback = Arc::new(CountingPlayback(AtomicUsize::new(0)));
        let service = KinewrightMcp::configured(
            core,
            playback.clone(),
            analysis,
            None,
            ConfirmationBroker::default(),
            false,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
        );
        let proof = service.frame_at(TimeCode(1)).unwrap();
        assert_eq!(proof.is_error, Some(false));
        let edit = service.apply_operation(
            "add_marker",
            TimelineRevision::default(),
            Operation::AddMarker {
                marker: Marker {
                    id: MarkerId(1),
                    position: TimeCode(1),
                    label: "Branch".to_owned(),
                    color_token: 0,
                },
            },
        );
        assert_eq!(edit.is_error, Some(false));
        assert_eq!(playback.0.load(AtomicOrdering::Relaxed), 0);
    }

    #[test]
    fn m31_agent_tools_expose_captions_qa_and_delivery_proofs() {
        let names = KinewrightMcp::tools()
            .unwrap()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect::<Vec<_>>();
        for name in [
            "get_caption_presets",
            "get_captions",
            "get_transcripts",
            "plan_caption_corrections",
            "add_styled_captions",
            "get_qa_report",
            "get_delivery_variants",
            "get_delivery_variant_storyboard",
            "get_editorial_readiness",
        ] {
            assert!(names.iter().any(|candidate| candidate == name));
        }

        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let result = service
            .delivery_variant_storyboard(DeliveryStoryboardArgs {
                aspect: DeliveryAspect::Vertical,
                focus_x_percent: 25,
                focus_y_percent: 50,
                storyboard: StoryboardArgs {
                    range: None,
                    frame_count: Some(2),
                    max_width: Some(64),
                },
            })
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        assert_eq!(
            result.structured_content.unwrap()["delivery_variant"]["aspect"],
            "vertical"
        );

        let readiness = service
            .editorial_readiness(&EditorialReadinessArgs {
                profile: DeliveryProfile::VerticalShort,
                check_silence: true,
                min_silence_source_frames: Some(TimeCode(20)),
                focus_x_percent: 50,
                focus_y_percent: 50,
                storyboard: StoryboardArgs {
                    range: None,
                    frame_count: Some(2),
                    max_width: Some(64),
                },
            })
            .unwrap();
        assert_eq!(readiness.is_error, Some(false));
        assert_eq!(readiness.structured_content.unwrap()["ready"], false);

        let readiness = service
            .editorial_readiness(&EditorialReadinessArgs {
                profile: DeliveryProfile::VerticalShort,
                check_silence: false,
                min_silence_source_frames: None,
                focus_x_percent: 50,
                focus_y_percent: 50,
                storyboard: StoryboardArgs {
                    range: None,
                    frame_count: Some(2),
                    max_width: Some(64),
                },
            })
            .unwrap();
        assert_eq!(readiness.is_error, Some(false));
        let readiness = readiness.structured_content.unwrap();
        assert_eq!(readiness["silence"]["checked"], false);
        assert_eq!(readiness["silence"]["pending_asset_ids"], json!([]));
        let qa_color_warning = readiness["qa"]["warning_issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|issue| issue["code"] == "source_color_metadata_uncertain")
            .expect("readiness should expose source colour review by asset");
        assert_eq!(qa_color_warning["asset"], 1);
        assert_eq!(qa_color_warning["severity"], "warning");
        let delivery_color_warning = readiness["delivery"]["warning_issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|issue| issue["code"] == "source_color_metadata_uncertain")
            .expect("delivery readiness should retain source colour review");
        assert_eq!(delivery_color_warning["asset"], 1);
    }

    #[test]
    fn caption_inspection_and_correction_planning_are_compact_and_revision_bound() {
        let (core, playback, analysis) = fixture();
        let operations = vec![
            Operation::AddTrack {
                track: Track {
                    id: TrackId(2),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            },
            Operation::AddTitle {
                track: TrackId(2),
                at: TimeCode::ZERO,
                duration: TimeCode(30),
                title: CaptionPreset::Social.title("Map Steady the Exped"),
            },
        ];
        let event = core
            .request(Command::DoBatchIfRevision {
                expected: TimelineRevision::default(),
                operations,
            })
            .unwrap();
        let Event::DocumentChanged { revision, .. } = event else {
            panic!("caption fixture should apply");
        };
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());

        let page = service
            .captions(CaptionListArgs {
                range: None,
                offset: None,
                limit: Some(1),
            })
            .unwrap();
        assert_eq!(page.is_error, Some(false));
        let page = page.structured_content.unwrap();
        assert_eq!(page["total"], 1);
        assert_eq!(page["captions"][0]["clip_id"], 2);
        assert_eq!(page["captions"][0]["text"], "Map Steady the Exped");

        let plan = service
            .plan_caption_corrections(CaptionCorrectionPlanArgs {
                expected_revision: revision,
                corrections: vec![CaptionCorrection {
                    clip_id: ClipId(2),
                    text: "River map steadies the expedition".to_owned(),
                }],
            })
            .unwrap();
        assert_eq!(plan.is_error, Some(false));
        let plan = plan.structured_content.unwrap();
        assert_eq!(plan["timeline_revision"], revision.0);
        assert_eq!(plan["prepared_edit_plan"]["plan_id"], 1);
        assert_eq!(plan["prepared_edit_plan"]["preview"]["operation_count"], 1);

        let unchanged = service
            .captions(CaptionListArgs {
                range: None,
                offset: None,
                limit: None,
            })
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(unchanged["captions"][0]["text"], "Map Steady the Exped");

        let stale = service
            .plan_caption_corrections(CaptionCorrectionPlanArgs {
                expected_revision: TimelineRevision::default(),
                corrections: vec![CaptionCorrection {
                    clip_id: ClipId(2),
                    text: "River map steadies the expedition".to_owned(),
                }],
            })
            .unwrap();
        assert_eq!(stale.is_error, Some(true));

        let media_clip = service
            .plan_caption_corrections(CaptionCorrectionPlanArgs {
                expected_revision: revision,
                corrections: vec![CaptionCorrection {
                    clip_id: ClipId(1),
                    text: "Not a caption".to_owned(),
                }],
            })
            .unwrap();
        assert_eq!(media_clip.is_error, Some(true));

        let committed = commit_prepared_plan(&service, &plan, revision);
        assert_eq!(committed.is_error, Some(false));
        let corrected = service
            .captions(CaptionListArgs {
                range: None,
                offset: None,
                limit: None,
            })
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(
            corrected["captions"][0]["text"],
            "River map steadies the expedition"
        );
    }

    fn commit_prepared_plan(
        service: &KinewrightMcp,
        plan: &serde_json::Value,
        revision: TimelineRevision,
    ) -> CallToolResult {
        service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    serde_json::json!({
                        "plan_id": plan["prepared_edit_plan"]["plan_id"],
                        "expected_revision": revision,
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap()
    }

    #[test]
    fn beat_montage_returns_an_inspectable_ready_plan_without_mutating() {
        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core.clone(),
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );

        let result = service.plan_beat_montage(&montage_plan_args()).unwrap();
        assert_eq!(result.is_error, Some(false));
        let result = result.structured_content.unwrap();
        assert_eq!(result["timeline_revision"], 0);
        assert_eq!(result["plan"]["shots"].as_array().unwrap().len(), 2);
        assert_eq!(
            result["plan"]["cut_anchors"][0]["beat"]["project_frame"],
            30
        );
        assert_eq!(
            result["plan"]["shots"][0]["source_range"],
            json!({"start": 10, "end": 40})
        );
        assert_eq!(
            result["prepared_edit_plan"]["preview"]["operation_count"],
            2
        );

        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected document query");
        };
        assert!(document.tracks[0].clips.is_empty());
    }

    #[test]
    fn beat_montage_validates_optional_cadence_before_preparing() {
        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let mut args = montage_plan_args();
        args.cadence = Some(BeatMontageCadenceContract {
            minimum_duration_buckets: 1,
            duration_bucket_frames: TimeCode(20),
            maximum_similar_run: 2,
            similar_tolerance_frames: TimeCode(8),
        });
        let result = service
            .plan_beat_montage(&args)
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(result["cadence"]["distinct_buckets"], json!([2]));
        assert_eq!(result["cadence"]["longest_similar_run"], 2);

        args.cadence = Some(BeatMontageCadenceContract {
            minimum_duration_buckets: 3,
            duration_bucket_frames: TimeCode(20),
            maximum_similar_run: 2,
            similar_tolerance_frames: TimeCode(8),
        });
        let rejected = service.plan_beat_montage(&args).unwrap();
        assert_eq!(rejected.is_error, Some(true));
        let message = rejected.content[0].as_text().unwrap().text.as_str();
        assert!(message.contains("beat montage cadence contract rejected prepared plan"));
        assert!(message.contains("requires at least 3 distinct buckets"));
    }

    #[test]
    fn beat_montage_schema_exposes_optional_cadence_and_anchor_repair_contracts() {
        let tool = KinewrightMcp::capability_tools()
            .unwrap()
            .into_iter()
            .find(|tool| tool.name == "plan_beat_montage")
            .expect("beat montage capability is registered");
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .expect("beat montage schema properties");
        assert!(properties.contains_key("cadence"));
        assert!(properties.contains_key("anchor_repair"));
        let schema = serde_json::to_string(&tool.input_schema).unwrap();
        assert!(
            tool.description
                .as_deref()
                .is_some_and(|description| description.contains("cadence contract")
                    && description.contains("remain exact unless anchor_repair"))
        );
        for field in [
            "minimum_duration_buckets",
            "duration_bucket_frames",
            "maximum_similar_run",
            "similar_tolerance_frames",
        ] {
            assert!(schema.contains(field), "cadence schema omitted {field}");
        }
        for field in ["maximum_movement_frames", "locked_anchor_indices"] {
            assert!(
                schema.contains(field),
                "anchor repair schema omitted {field}"
            );
        }
        let repair_schema = tool.input_schema["$defs"]
            .as_object()
            .and_then(|definitions| {
                definitions.values().find(|schema| {
                    schema["properties"].as_object().is_some_and(|properties| {
                        properties.contains_key("maximum_movement_frames")
                    })
                })
            })
            .expect("anchor repair definition");
        let repair_required = repair_schema["required"]
            .as_array()
            .expect("anchor repair required fields");
        assert!(
            repair_required
                .iter()
                .any(|field| field == "maximum_movement_frames")
        );
        assert!(
            repair_required
                .iter()
                .all(|field| field != "locked_anchor_indices")
        );
        assert!(
            !tool
                .input_schema
                .get("required")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|required| required.iter().any(|field| field == "cadence"))
        );
        assert!(
            !tool
                .input_schema
                .get("required")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|required| required.iter().any(|field| field == "anchor_repair"))
        );
    }

    #[test]
    fn beat_montage_preserves_explicit_model_selected_anchor() {
        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let mut args = montage_plan_args();
        args.cut_anchor_frames = Some(vec![TimeCode(30)]);
        let result = service
            .plan_beat_montage(&args)
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(
            result["plan"]["cut_anchors"][0]["beat"]["project_frame"],
            30
        );
        assert!(result["anchor_repair"].is_null());

        args.cut_anchor_frames = Some(vec![TimeCode(31)]);
        let rejected = service.plan_beat_montage(&args).unwrap();
        assert_eq!(rejected.is_error, Some(true));
        assert!(
            rejected.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("not an eligible beat for music asset")
        );
    }

    #[test]
    fn beat_montage_repairs_preferred_anchor_with_bounded_inspectable_evidence() {
        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core.clone(),
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let mut args = montage_plan_args();
        args.cut_anchor_frames = Some(vec![TimeCode(31)]);
        args.anchor_repair = Some(BeatMontageAnchorRepairArgs {
            maximum_movement_frames: TimeCode(2),
            locked_anchor_indices: Vec::new(),
        });

        let result = service
            .plan_beat_montage(&args)
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(
            result["plan"]["cut_anchors"][0]["beat"]["project_frame"],
            30
        );
        assert_eq!(result["plan"]["shots"][0]["asset"], 1);
        assert_eq!(result["plan"]["shots"][1]["asset"], 2);
        assert_eq!(
            result["plan"]["shots"][0]["source_envelope"],
            json!({"start": 10, "end": 100})
        );
        assert_eq!(
            result["plan"]["shots"][1]["source_envelope"],
            json!({"start": 20, "end": 110})
        );
        assert_eq!(result["anchor_repair"]["repaired"], true);
        assert_eq!(
            result["anchor_repair"]["preferred_anchor_frames"],
            json!([31])
        );
        assert_eq!(
            result["anchor_repair"]["resolved_anchor_frames"],
            json!([30])
        );
        assert_eq!(result["anchor_repair"]["signed_delta_frames"], json!([-1]));
        assert_eq!(result["anchor_repair"]["absolute_delta_frames"], json!([1]));
        assert_eq!(result["anchor_repair"]["maximum_absolute_delta_frames"], 1);
        assert_eq!(result["anchor_repair"]["total_absolute_delta_frames"], 1);
        assert_eq!(result["anchor_repair"]["maximum_movement_frames"], 2);
        assert_eq!(
            result["prepared_edit_plan"]["preview"]["operation_count"],
            2
        );

        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected document query");
        };
        assert!(document.tracks[0].clips.is_empty());
    }

    #[test]
    fn beat_montage_anchor_repair_enforces_opt_in_bounds_and_locks() {
        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let mut args = montage_plan_args();
        args.anchor_repair = Some(BeatMontageAnchorRepairArgs {
            maximum_movement_frames: TimeCode(2),
            locked_anchor_indices: Vec::new(),
        });
        let missing_anchors = service.plan_beat_montage(&args).unwrap();
        assert_eq!(missing_anchors.is_error, Some(true));
        assert!(
            missing_anchors.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("anchor_repair requires explicit cut_anchor_frames")
        );

        args.cut_anchor_frames = Some(vec![TimeCode(31)]);
        args.anchor_repair.as_mut().unwrap().maximum_movement_frames = TimeCode(-1);
        let negative = service.plan_beat_montage(&args).unwrap();
        assert_eq!(negative.is_error, Some(true));
        assert!(
            negative.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("must be non-negative")
        );

        args.anchor_repair.as_mut().unwrap().maximum_movement_frames = TimeCode::ZERO;
        let bounded = service.plan_beat_montage(&args).unwrap();
        assert_eq!(bounded.is_error, Some(true));
        assert!(
            bounded.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("within maximum_movement_frames=0")
        );
        let settings = args.anchor_repair.as_mut().unwrap();
        settings.maximum_movement_frames = TimeCode(2);
        settings.locked_anchor_indices = vec![0];
        let locked = service.plan_beat_montage(&args).unwrap();
        assert_eq!(locked.is_error, Some(true));
        assert!(
            locked.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("not an eligible beat for music asset")
        );

        args.anchor_repair.as_mut().unwrap().locked_anchor_indices = vec![0, 0];
        let duplicates = service.plan_beat_montage(&args).unwrap();
        assert_eq!(duplicates.is_error, Some(true));
        assert!(
            duplicates.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("must be strictly increasing and unique")
        );

        args.anchor_repair.as_mut().unwrap().locked_anchor_indices = vec![1];
        let out_of_range_lock = service.plan_beat_montage(&args).unwrap();
        assert_eq!(out_of_range_lock.is_error, Some(true));
        assert!(
            out_of_range_lock.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("invalid beat montage anchor-repair settings")
        );
    }

    #[test]
    fn beat_montage_bounded_failure_returns_one_exact_feasible_retry() {
        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let mut args = montage_plan_args();
        args.cut_anchor_frames = Some(vec![TimeCode(31)]);
        args.anchor_repair = Some(BeatMontageAnchorRepairArgs {
            maximum_movement_frames: TimeCode::ZERO,
            locked_anchor_indices: Vec::new(),
        });

        let rejected = service.plan_beat_montage(&args).unwrap();
        assert_eq!(rejected.is_error, Some(true));
        assert!(
            rejected.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("reuse it instead of guessing")
        );
        let recovery = rejected.structured_content.unwrap();
        assert_eq!(recovery["status"], "bounded_anchor_repair_infeasible");
        let feasible = &recovery["nearest_globally_feasible"];
        assert_eq!(feasible["cut_anchor_frames"], json!([30]));
        assert_eq!(feasible["shot_durations"], json!([30, 30]));
        assert_eq!(
            feasible["exact_retry_patch"],
            json!({
                "cut_anchor_frames": [30],
                "anchor_repair": {
                    "maximum_movement_frames": 0,
                    "locked_anchor_indices": [],
                },
            })
        );

        args.cut_anchor_frames = Some(vec![TimeCode(30)]);
        let exact_retry = service.plan_beat_montage(&args).unwrap();
        assert_eq!(exact_retry.is_error, Some(false));
        assert_eq!(
            exact_retry.structured_content.unwrap()["plan"]["cut_anchors"][0]["beat"]["project_frame"],
            30
        );
    }

    #[test]
    fn beat_montage_surfaces_source_capacity_and_repair_hint() {
        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let mut args = montage_plan_args();
        args.selects[0].source_range = TranscriptRangeArgs {
            start: TimeCode::ZERO,
            end: TimeCode(20),
        };

        let rejected = service.plan_beat_montage(&args).unwrap();
        assert_eq!(rejected.is_error, Some(true));
        let message = rejected.content[0].as_text().unwrap().text.as_str();
        assert!(message.contains("can supply at most 20 project frames"));
        assert!(
            message.contains(
                "reassign this select to a shorter slot or select a larger source envelope"
            )
        );
    }

    #[test]
    fn beat_montage_reports_music_analysis_pending_and_failure_explicitly() {
        let (pending_core, pending_analysis) = montage_fixture(BeatStatus::NotRequested);
        let pending_service = KinewrightMcp::new(
            pending_core,
            pending_analysis.clone(),
            pending_analysis.clone(),
            ConfirmationBroker::default(),
        );
        let pending = pending_service
            .plan_beat_montage(&montage_plan_args())
            .unwrap();
        assert_eq!(pending.is_error, Some(true));
        assert!(
            pending.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("still pending for assets [AssetId(9)]")
        );
        assert_eq!(
            *pending_analysis.beat_requests.lock().unwrap(),
            vec![AssetId(9)]
        );

        let (failed_core, failed_analysis) =
            montage_fixture(BeatStatus::Failed("decoder stopped".to_owned()));
        let failed_service = KinewrightMcp::new(
            failed_core,
            failed_analysis.clone(),
            failed_analysis.clone(),
            ConfirmationBroker::default(),
        );
        let failed = failed_service
            .plan_beat_montage(&montage_plan_args())
            .unwrap();
        assert_eq!(failed.is_error, Some(true));
        assert!(
            failed.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("beat analysis failed: decoder stopped")
        );
        assert!(failed_analysis.beat_requests.lock().unwrap().is_empty());
    }

    #[test]
    fn beat_montage_is_internal_and_invocable_through_the_compact_dispatcher() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        assert!(registry.iter().any(|tool| tool.name == "plan_beat_montage"));
        assert!(
            KinewrightMcp::served_tools()
                .unwrap()
                .iter()
                .all(|tool| tool.name != "plan_beat_montage")
        );

        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let invoked = service
            .call_exposed_blocking(
                CallToolRequestParams::new("invoke_capability").with_arguments(
                    json!({
                        "name": "plan_beat_montage",
                        "arguments": {
                            "target_track_id": 1,
                            "music_asset_id": 9,
                            "timeline_range": {"start": 0, "end": 60},
                            "selects": [
                                {"asset_id": 1, "source_range": {"start": 10, "end": 100}},
                                {"asset_id": 2, "source_range": {"start": 20, "end": 110}}
                            ],
                            "cut_anchor_frames": [31],
                            "anchor_repair": {
                                "maximum_movement_frames": 2,
                                "locked_anchor_indices": []
                            },
                            "cadence": {
                                "minimum_duration_buckets": 1,
                                "duration_bucket_frames": 20,
                                "maximum_similar_run": 2,
                                "similar_tolerance_frames": 8
                            }
                        }
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(invoked.is_error, Some(false));
        let invoked = invoked.structured_content.unwrap();
        assert_eq!(invoked["plan"]["shots"].as_array().unwrap().len(), 2);
        assert_eq!(invoked["anchor_repair"]["repaired"], true);
        assert_eq!(
            invoked["anchor_repair"]["preferred_anchor_frames"],
            json!([31])
        );
        assert_eq!(
            invoked["anchor_repair"]["resolved_anchor_frames"],
            json!([30])
        );
    }

    #[test]
    fn beat_montage_prepared_plan_commits_gaplessly() {
        let (core, analysis) = montage_fixture(ready_montage_status());
        let service = KinewrightMcp::new(
            core.clone(),
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let planned = service
            .plan_beat_montage(&montage_plan_args())
            .unwrap()
            .structured_content
            .unwrap();

        let committed = commit_prepared_plan(&service, &planned, TimelineRevision::default());
        assert_eq!(committed.is_error, Some(false));
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected document query");
        };
        let clips = &document.tracks[0].clips;
        assert_eq!(clips.len(), 2);
        assert_eq!(clips[0].timeline_start, TimeCode::ZERO);
        assert_eq!(clips[1].timeline_start, TimeCode(30));
        assert_eq!(clips[0].source_range, TimeCode(10)..TimeCode(40));
        assert_eq!(clips[1].source_range, TimeCode(20)..TimeCode(50));
    }

    #[test]
    fn music_structure_is_ready_filtered_and_does_not_mutate() {
        let beats = vec![
            TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode::ZERO,
                project_frame: TimeCode::ZERO,
                strength_basis_points: 9_000,
                estimated_bpm_milli: 120_000,
            },
            TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode(30),
                project_frame: TimeCode(30),
                strength_basis_points: 4_000,
                estimated_bpm_milli: 120_000,
            },
            TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode(60),
                project_frame: TimeCode(60),
                strength_basis_points: 8_000,
                estimated_bpm_milli: 120_000,
            },
            TimelineBeat {
                asset: AssetId(1),
                track: TrackId(1),
                clip: ClipId(1),
                source_frame: TimeCode(30),
                project_frame: TimeCode(30),
                strength_basis_points: 10_000,
                estimated_bpm_milli: 120_000,
            },
        ];
        let (core, analysis) = music_structure_fixture(ready_music_structure_status(), beats);
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let before = service.document().unwrap();
        let result = service
            .music_structure(&MusicStructureArgs {
                music_asset_id: AssetId(9),
                range: Some(TranscriptRangeArgs {
                    start: TimeCode::ZERO,
                    end: TimeCode(100),
                }),
                min_strength: Some(50.0),
                meter_beats: Some(4),
                phrase_bars: Some(2),
                structural_only: false,
            })
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["analysis_status"], "ready");
        assert_eq!(structured["heuristic"], true);
        assert!(
            structured["disclaimer"]
                .as_str()
                .unwrap()
                .contains("not guaranteed music theory")
        );
        assert_eq!(structured["parameters"]["meter_beats"], 4);
        assert_eq!(structured["parameters"]["phrase_bars"], 2);
        assert_eq!(
            structured["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|candidate| candidate["project_frame"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            vec![0, 60]
        );
        assert!(
            structured["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .all(|candidate| candidate["asset"] == 9)
        );
        assert_eq!(&*service.document().unwrap(), &*before);
        assert!(
            service
                .prepared_plans
                .lock()
                .unwrap()
                .get(PreparedPlanId(1))
                .is_none()
        );
    }

    #[test]
    fn music_structure_structural_only_compacts_ordinary_candidates_and_reports_counts() {
        let beats = vec![
            TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode::ZERO,
                project_frame: TimeCode::ZERO,
                strength_basis_points: 9_000,
                estimated_bpm_milli: 120_000,
            },
            TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode(30),
                project_frame: TimeCode(30),
                strength_basis_points: 4_000,
                estimated_bpm_milli: 120_000,
            },
            TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode(60),
                project_frame: TimeCode(60),
                strength_basis_points: 8_000,
                estimated_bpm_milli: 120_000,
            },
        ];
        let (core, analysis) = music_structure_fixture(ready_music_structure_status(), beats);
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let result = service
            .music_structure(&MusicStructureArgs {
                music_asset_id: AssetId(9),
                range: Some(TranscriptRangeArgs {
                    start: TimeCode::ZERO,
                    end: TimeCode(100),
                }),
                min_strength: Some(0.0),
                meter_beats: Some(4),
                phrase_bars: Some(2),
                structural_only: true,
            })
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["structural_only"], true);
        assert_eq!(structured["total_candidate_count"], 3);
        assert_eq!(structured["returned_candidate_count"], 1);
        assert_eq!(structured["omitted_ordinary_candidate_count"], 2);
        assert!(
            structured["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .all(|candidate| candidate["role"] != "beat")
        );
    }

    #[test]
    fn music_structure_reports_pending_and_failed_analysis_lifecycle() {
        let (pending_core, pending_analysis) = music_structure_fixture(
            BeatStatus::NotRequested,
            vec![TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode(30),
                project_frame: TimeCode(30),
                strength_basis_points: 9_000,
                estimated_bpm_milli: 120_000,
            }],
        );
        let pending_service = KinewrightMcp::new(
            pending_core,
            pending_analysis.clone(),
            pending_analysis.clone(),
            ConfirmationBroker::default(),
        );
        let pending = pending_service
            .music_structure(&MusicStructureArgs {
                music_asset_id: AssetId(9),
                range: None,
                min_strength: None,
                meter_beats: None,
                phrase_bars: None,
                structural_only: false,
            })
            .unwrap();
        assert_eq!(pending.is_error, Some(true));
        assert!(
            pending.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("still pending for assets [AssetId(9)]")
        );
        assert_eq!(
            *pending_analysis.beat_requests.lock().unwrap(),
            vec![AssetId(9)]
        );

        let (failed_core, failed_analysis) =
            music_structure_fixture(BeatStatus::Failed("decoder stopped".to_owned()), Vec::new());
        let failed_service = KinewrightMcp::new(
            failed_core,
            failed_analysis.clone(),
            failed_analysis.clone(),
            ConfirmationBroker::default(),
        );
        let failed = failed_service
            .music_structure(&MusicStructureArgs {
                music_asset_id: AssetId(9),
                range: None,
                min_strength: None,
                meter_beats: None,
                phrase_bars: None,
                structural_only: false,
            })
            .unwrap();
        assert_eq!(failed.is_error, Some(true));
        assert!(
            failed.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("beat analysis failed: decoder stopped")
        );
        assert!(failed_analysis.beat_requests.lock().unwrap().is_empty());
    }

    #[test]
    fn music_structure_is_internal_and_invocable_through_compact_dispatcher() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let tool = registry
            .iter()
            .find(|tool| tool.name == "get_music_structure")
            .expect("music structure is registered");
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .expect("music structure schema properties");
        assert!(properties.contains_key("structural_only"));
        assert!(
            KinewrightMcp::served_tools()
                .unwrap()
                .iter()
                .all(|tool| tool.name != "get_music_structure")
        );

        let (core, analysis) = music_structure_fixture(
            ready_music_structure_status(),
            vec![TimelineBeat {
                asset: AssetId(9),
                track: TrackId(2),
                clip: ClipId(90),
                source_frame: TimeCode(30),
                project_frame: TimeCode(30),
                strength_basis_points: 9_000,
                estimated_bpm_milli: 120_000,
            }],
        );
        let service = KinewrightMcp::new(
            core,
            analysis.clone(),
            analysis,
            ConfirmationBroker::default(),
        );
        let invoked = service
            .call_exposed_blocking(
                CallToolRequestParams::new("invoke_capability").with_arguments(
                    json!({
                        "name": "get_music_structure",
                        "arguments": {
                            "music_asset_id": 9,
                            "range": {"start": 0, "end": 90},
                            "min_strength": 0,
                            "meter_beats": 4,
                            "phrase_bars": 4,
                            "structural_only": true
                        }
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(invoked.is_error, Some(false));
        let structured = invoked.structured_content.unwrap();
        assert_eq!(structured["structural_only"], true);
        assert_eq!(structured["total_candidate_count"], 1);
        assert_eq!(structured["returned_candidate_count"], 1);
        assert_eq!(structured["omitted_ordinary_candidate_count"], 0);
        assert_eq!(structured["candidates"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn m41_media_status_reports_dynamic_availability_jobs_and_preview_limits() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let result = service
            .call_blocking(CallToolRequestParams::new("get_media_status"))
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let value = result.structured_content.unwrap();
        assert_eq!(value["timeline_revision"], 0);
        assert_eq!(value["preview"]["mode"], "in_memory");
        assert_eq!(value["preview"]["max_width"], 1_280);
        assert_eq!(value["preview"]["persistent"], false);
        assert_eq!(value["preview"]["generated_proxy_supported"], false);
        assert_eq!(value["assets"].as_array().unwrap().len(), 1);
        assert_eq!(value["assets"][0]["path"], "fixture.mp4");
        assert_eq!(
            value["assets"][0]["availability"]["kind"],
            "online_unverified"
        );
        assert_eq!(
            value["assets"][0]["analysis_jobs"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }

    #[test]
    fn m41_timeline_proofs_ignore_offline_media_pool_assets_until_referenced() {
        let (seed_core, _, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed).clone();
        let mut unused = document.media_pool[0].clone();
        unused.id = AssetId(2);
        unused.path = PathBuf::from("unused-offline.mp4");
        document.media_pool.push(unused);
        document.validate().unwrap();

        let offline = MediaAvailabilityStatus {
            kind: MediaAvailabilityKind::OfflineMissing,
            observed_fingerprint: None,
            reason: Some("test source is offline".to_owned()),
        };
        let media = Arc::new(NoopMedia {
            availability_by_asset: BTreeMap::from([(AssetId(2), offline)]),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(
            Core::for_test(document.clone()).unwrap(),
            media.clone(),
            media,
            ConfirmationBroker::default(),
        );
        assert!(
            service
                .document_availability_error(&document, "frame proof")
                .is_none(),
            "an unused offline bin item must not block a timeline proof"
        );

        document.tracks[0].clips[0].asset = AssetId(2);
        assert!(
            service
                .document_availability_error(&document, "frame proof")
                .is_some(),
            "a referenced offline source must block the proof explicitly"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn cc1_color_proof_preflight_is_scoped_to_active_visual_layers() {
        let (seed_core, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let managed_source = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        };
        let mut document = (*seed).clone();
        document.media_pool[0].color_description = managed_source.clone();

        let mut later_video = document.media_pool[0].clone();
        later_video.id = AssetId(2);
        later_video.name = "later-offline-video".to_owned();
        later_video.path = PathBuf::from("later-offline.mp4");
        let mut offline_audio = later_video.clone();
        offline_audio.id = AssetId(3);
        offline_audio.name = "offline-audio".to_owned();
        offline_audio.path = PathBuf::from("offline-audio.wav");
        offline_audio.kind = MediaKind::Audio;
        let mut offline_overlay = later_video.clone();
        offline_overlay.id = AssetId(4);
        offline_overlay.name = "active-offline-overlay".to_owned();
        offline_overlay.path = PathBuf::from("active-offline-overlay.mp4");
        document
            .media_pool
            .extend([later_video, offline_audio, offline_overlay]);

        let mut later_clip = document.tracks[0].clips[0].clone();
        later_clip.id = ClipId(2);
        later_clip.asset = AssetId(2);
        later_clip.timeline_start = TimeCode(60);
        later_clip.source_range = TimeCode::ZERO..TimeCode(30);
        document.tracks[0].clips.push(later_clip);

        let mut audio_clip = document.tracks[0].clips[0].clone();
        audio_clip.id = ClipId(3);
        audio_clip.asset = AssetId(3);
        audio_clip.source_range = TimeCode::ZERO..TimeCode(60);
        document.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![audio_clip],
        });
        document.duration = TimeCode(90);
        document.validate().unwrap();

        let proof_args = || RenderColorProofArgs {
            effect_id: None,
            look_comparison: None,
            matte_comparison: None,
            expected_revision: TimelineRevision(0),
            clip_id: ClipId(1),
            timecode: TimeCode(12),
            profile_assumption: None,
            parameters: BTreeMap::new(),
        };
        let offline = |reason: &str| MediaAvailabilityStatus {
            kind: MediaAvailabilityKind::OfflineMissing,
            observed_fingerprint: None,
            reason: Some(reason.to_owned()),
        };
        let media_for = |availability_by_asset| {
            Arc::new(NoopMedia {
                availability_by_asset,
                thumbnail_frames: BTreeMap::from([(
                    TimeCode(12),
                    RgbaImage {
                        width: 2,
                        height: 2,
                        pixels: [32, 32, 32, 255].repeat(4),
                    },
                )]),
                candidate_thumbnail_frames: BTreeMap::from([(
                    TimeCode(12),
                    RgbaImage {
                        width: 2,
                        height: 2,
                        pixels: [96, 64, 32, 255].repeat(4),
                    },
                )]),
                ..NoopMedia::default()
            })
        };

        let media = media_for(BTreeMap::from([
            (AssetId(2), offline("later video is offline")),
            (AssetId(3), offline("audio is offline")),
        ]));
        let service = KinewrightMcp::new(
            Core::for_test(document.clone()).unwrap(),
            playback.clone(),
            media.clone(),
            ConfirmationBroker::default(),
        );
        let result = service.render_color_proof(&proof_args()).unwrap();
        assert_eq!(result.is_error, Some(false));
        let manifest = result.structured_content.unwrap();
        assert_eq!(
            manifest["active_rendered_sources"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(manifest["active_rendered_sources"][0]["asset_id"], 1);

        let mut overlay_document = document.clone();
        let mut overlay_clip = overlay_document.tracks[0].clips[0].clone();
        overlay_clip.id = ClipId(4);
        overlay_clip.asset = AssetId(4);
        overlay_document.tracks.push(Track {
            id: TrackId(3),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![overlay_clip],
        });
        overlay_document.validate().unwrap();
        let media = media_for(BTreeMap::from([(
            AssetId(4),
            offline("active overlay is offline"),
        )]));
        let service = KinewrightMcp::new(
            Core::for_test(overlay_document.clone()).unwrap(),
            playback.clone(),
            media.clone(),
            ConfirmationBroker::default(),
        );
        let result = service.render_color_proof(&proof_args()).unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "media_offline");
        assert_eq!(structured["details"]["clip_id"], 4);
        assert_eq!(structured["details"]["asset_id"], 4);

        let mut freeze_document = overlay_document;
        freeze_document.tracks[2].clips[0].content =
            kinewright_core::ClipContent::Freeze(kinewright_core::FreezeFrame {
                source_frame: TimeCode(3),
            });
        freeze_document.validate().unwrap();
        let media = media_for(BTreeMap::from([(
            AssetId(4),
            offline("active freeze source is offline"),
        )]));
        let service = KinewrightMcp::new(
            Core::for_test(freeze_document).unwrap(),
            playback.clone(),
            media,
            ConfirmationBroker::default(),
        );
        let result = service.render_color_proof(&proof_args()).unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "media_offline");
        assert_eq!(structured["details"]["clip_id"], 4);

        let media = media_for(BTreeMap::from([(
            AssetId(1),
            offline("selected source is offline"),
        )]));
        let service = KinewrightMcp::new(
            Core::for_test(document).unwrap(),
            playback,
            media,
            ConfirmationBroker::default(),
        );
        let result = service.render_color_proof(&proof_args()).unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "media_offline");
        assert_eq!(structured["details"]["clip_id"], 1);
        assert_eq!(structured["details"]["asset_id"], 1);
    }

    #[test]
    fn cc1_color_proof_blocks_an_unsupported_non_selected_active_layer() {
        let (seed_core, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let managed_source = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        };
        let mut document = (*seed).clone();
        document.media_pool[0].color_description = managed_source;

        let mut overlay_asset = document.media_pool[0].clone();
        overlay_asset.id = AssetId(2);
        overlay_asset.name = "unsupported-overlay".to_owned();
        overlay_asset.path = PathBuf::from("unsupported-overlay.mp4");
        overlay_asset.color_description = ColorDescription::unknown();
        document.media_pool.push(overlay_asset);
        let mut overlay_clip = document.tracks[0].clips[0].clone();
        overlay_clip.id = ClipId(4);
        overlay_clip.asset = AssetId(2);
        overlay_clip.effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(41),
            name: "look_lut".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        });
        document.tracks.push(Track {
            id: TrackId(9),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![overlay_clip],
        });
        document.validate().unwrap();

        let media = Arc::new(NoopMedia {
            thumbnail_frames: BTreeMap::from([(
                TimeCode(12),
                RgbaImage {
                    width: 2,
                    height: 2,
                    pixels: [32, 32, 32, 255].repeat(4),
                },
            )]),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(
            Core::for_test(document).unwrap(),
            playback,
            media,
            ConfirmationBroker::default(),
        );
        let result = service
            .render_color_proof(&RenderColorProofArgs {
                effect_id: None,
                look_comparison: None,
                matte_comparison: None,
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(12),
                profile_assumption: None,
                parameters: BTreeMap::from([("exposure_milli_stops".to_owned(), 500)]),
            })
            .unwrap();

        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "active_layer_needs_color_override");
        assert_eq!(structured["details"]["clip_id"], 4);
        assert_eq!(structured["details"]["asset_id"], 2);
        assert!(structured["details"]["field"].is_string());
        assert!(structured["details"]["observed"].is_string());
        assert!(structured["details"]["allowed"].is_string());

        let warnings = structured["details"]["unsupported_layer_warnings"]
            .as_array()
            .expect("the refusal carries the non-blocking layer warnings");
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert_eq!(warnings[0]["code"], "legacy_lut_stage");
        assert_eq!(warnings[0]["clip_id"], 4);
        assert_eq!(warnings[0]["asset_id"], 2);
        assert_eq!(warnings[0]["effect_id"], 41);
        assert_eq!(
            warnings[0]["blocking"], false,
            "the blocking source is the error, never a warning"
        );
    }

    #[test]
    fn m41_cache_status_and_scoped_clear_are_typed_and_proxy_failure_is_explicit() {
        let (core, playback, _) = fixture();
        let media = Arc::new(NoopMedia {
            cache_inventory: Some(MediaCacheInventory {
                families: vec![kinewright_core::MediaCacheFamilyStatus {
                    family: MediaCacheFamily::VisualAssets,
                    supported: true,
                    root: Some(PathBuf::from("visual-assets/v1")),
                    file_count: 3,
                    bytes: 120,
                    may_repopulate: true,
                    note: Some("test inventory".to_owned()),
                }],
            }),
            clear_cache_result: Some(MediaCacheClearResult {
                family: MediaCacheFamily::VisualAssets,
                supported: true,
                removed_file_count: 3,
                removed_bytes: 120,
                may_repopulate: true,
                note: Some("test clear".to_owned()),
            }),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(core, playback, media, ConfirmationBroker::default());

        let status = service
            .call_blocking(CallToolRequestParams::new("get_cache_status"))
            .unwrap();
        assert_eq!(status.is_error, Some(false));
        assert_eq!(
            status.structured_content.unwrap()["families"][0]["file_count"],
            3
        );

        let clear = service
            .call_blocking(
                CallToolRequestParams::new("clear_media_cache").with_arguments(
                    json!({"family": "visual_assets"})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(clear.is_error, Some(false));
        assert_eq!(clear.structured_content.unwrap()["removed_bytes"], 120);

        let unsupported = service
            .call_blocking(
                CallToolRequestParams::new("clear_media_cache").with_arguments(
                    json!({"family": "generated_proxy"})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(unsupported.is_error, Some(true));
        let value = unsupported.structured_content.unwrap();
        assert_eq!(value["family"], "generated_proxy");
        assert_eq!(value["code"], "unsupported_generated_proxy");
        assert_eq!(value["supported"], false);
    }

    #[test]
    fn m41_relink_probes_applies_one_undoable_operation_and_rejects_known_mismatch() {
        let known = fingerprint(8, 'a');
        let (service, core, media) = relink_service(known.clone(), known.clone());
        let applied = service
            .call_blocking(relink_request(0, 1, "moved/replacement.mp4", false))
            .unwrap();
        assert_eq!(applied.is_error, Some(false));
        assert_eq!(
            media.probe_paths.lock().unwrap().as_slice(),
            [PathBuf::from("moved/replacement.mp4")]
        );
        let (revision, document) = service.snapshot().unwrap();
        assert_eq!(revision, TimelineRevision(1));
        assert_eq!(
            document.asset(AssetId(1)).unwrap().path,
            PathBuf::from("moved/replacement.mp4")
        );

        let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
            panic!("relink should be undoable");
        };
        assert_eq!(
            doc.asset(AssetId(1)).unwrap().path,
            PathBuf::from("fixture.mp4")
        );

        let (service, _, _) = relink_service(known, fingerprint(8, 'b'));
        let mismatch = service
            .call_blocking(relink_request(0, 1, "wrong-content.mp4", false))
            .unwrap();
        assert_eq!(mismatch.is_error, Some(true));
        assert!(
            mismatch.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("fingerprint")
        );
        assert_eq!(service.snapshot().unwrap().0, TimelineRevision(0));
        assert_eq!(
            service
                .snapshot()
                .unwrap()
                .1
                .asset(AssetId(1))
                .unwrap()
                .path,
            PathBuf::from("fixture.mp4")
        );

        let mut metadata_mismatch = relink_probe_asset(fingerprint(8, 'a'));
        metadata_mismatch.duration = TimeCode(59);
        let (service, _, _) = relink_service_with_probe(fingerprint(8, 'a'), metadata_mismatch);
        let mismatch = service
            .call_blocking(relink_request(0, 1, "wrong-duration.mp4", false))
            .unwrap();
        assert_eq!(mismatch.is_error, Some(true));
        assert!(
            mismatch.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("duration")
        );
        assert_eq!(service.snapshot().unwrap().0, TimelineRevision(0));
    }

    #[test]
    fn m41_relink_requires_legacy_opt_in_and_stale_revision_preflights_before_probe() {
        let candidate_fingerprint = fingerprint(8, 'a');
        let (service, _, media) = relink_service(
            MediaSourceFingerprint::unknown(),
            candidate_fingerprint.clone(),
        );
        let refused = service
            .call_blocking(relink_request(0, 1, "legacy-replacement.mp4", false))
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        assert!(
            refused.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("allow_unverified_source")
        );
        assert_eq!(service.snapshot().unwrap().0, TimelineRevision(0));

        let accepted = service
            .call_blocking(relink_request(0, 1, "legacy-replacement.mp4", true))
            .unwrap();
        assert_eq!(accepted.is_error, Some(false));
        assert!(
            service
                .snapshot()
                .unwrap()
                .1
                .asset(AssetId(1))
                .unwrap()
                .source_fingerprint
                .is_verified()
        );

        let before_probe_count = media.probe_paths.lock().unwrap().len();
        let stale = service
            .call_blocking(relink_request(0, 1, "stale.mp4", true))
            .unwrap();
        assert_eq!(stale.is_error, Some(true));
        assert!(
            stale.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("revision conflict")
        );
        assert_eq!(media.probe_paths.lock().unwrap().len(), before_probe_count);
    }

    #[test]
    fn m41_relink_is_not_available_through_generated_operation_or_edit_plan() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        assert!(registry.iter().any(|tool| tool.name == "relink_media"));
        assert!(registry.iter().all(|tool| tool.name != "relink_asset"));
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let result = service
            .call_blocking(
                CallToolRequestParams::new("apply_edit_plan").with_arguments(
                    json!({
                        "expected_revision": 0,
                        "operations": [{
                            "op": "relink_asset",
                            "asset": 1,
                            "candidate": {
                                "path": "bypass.mp4",
                                "fingerprint": {},
                                "kind": "Video",
                                "fps": {"numerator": 30, "denominator": 1},
                                "duration": 60,
                                "resolution": [320, 180]
                            },
                            "allow_unverified_source": true
                        }]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("relink_media")
        );
    }

    /// A `width × height` coverage raster whose codes come from `code(x, y)`.
    ///
    /// Built as a plain RGBA buffer, so no CC5 code path can prove its own
    /// statistics.
    fn matte_coverage_raster(width: u32, height: u32, code: impl Fn(u32, u32) -> u8) -> RgbaImage {
        let mut pixels = Vec::with_capacity((width as usize) * (height as usize) * 4);
        for y in 0..height {
            for x in 0..width {
                let value = code(x, y);
                pixels.extend_from_slice(&[value, value, value, 255]);
            }
        }
        RgbaImage {
            width,
            height,
            pixels,
        }
    }

    /// A service whose clip carries one matted `color_wheels` node.
    fn matte_service(coverage: Option<RgbaImage>) -> (KinewrightMcp, Core) {
        matte_service_with(coverage, BTreeMap::new(), Vec::new())
    }

    fn matte_service_with(
        coverage: Option<RgbaImage>,
        extra_matte_parameters: BTreeMap<String, i64>,
        extra_effects: Vec<Effect>,
    ) -> (KinewrightMcp, Core) {
        let (seed, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed_document)) =
            seed.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed_document).clone();
        document.media_pool[0].color_description = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        };
        document.lut_assets.push(kinewright_core::LutAsset {
            id: kinewright_core::LutAssetId(1),
            sha256: "b".repeat(64),
            title: "transform".to_owned(),
            kind: kinewright_core::LutAssetKind::Cube3d,
            size: 17,
            byte_len: 1_024,
            domain_min_millionths: [0; 3],
            domain_max_millionths: [1_000_000; 3],
            source: kinewright_core::LutAssetSource::Builtin {
                name: "neutral".to_owned(),
            },
        });
        let mut parameters = BTreeMap::from([
            (
                "gain_red_thousandths".to_owned(),
                ParamValue::Integer(1_200),
            ),
            ("matte_enabled".to_owned(), ParamValue::Integer(1)),
            ("matte_window_count".to_owned(), ParamValue::Integer(1)),
        ]);
        for (name, value) in extra_matte_parameters {
            parameters.insert(name, ParamValue::Integer(value));
        }
        document.tracks[0].clips[0].effects = extra_effects
            .into_iter()
            .chain(std::iter::once(Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(1),
                name: "color_wheels".to_owned(),
                parameters,
                keyframes: BTreeMap::new(),
            }))
            .collect();
        let media = Arc::new(NoopMedia {
            matte_coverage: coverage,
            ..NoopMedia::default()
        });
        let core = Core::for_test(document).unwrap();
        let service =
            KinewrightMcp::new(core.clone(), playback, media, ConfirmationBroker::default());
        (service, core)
    }

    /// A service whose clip carries one matted `color_wheels` node and whose
    /// analysis backend answers thumbnails from `frames`.
    fn matte_track_service(
        frames: BTreeMap<TimeCode, RgbaImage>,
        extra_matte_parameters: BTreeMap<String, i64>,
        extra_effects: Vec<Effect>,
    ) -> (KinewrightMcp, Core) {
        let (seed, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed_document)) =
            seed.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed_document).clone();
        let mut parameters = BTreeMap::from([
            ("matte_enabled".to_owned(), ParamValue::Integer(1)),
            ("matte_window_count".to_owned(), ParamValue::Integer(1)),
        ]);
        for (name, value) in extra_matte_parameters {
            parameters.insert(name, ParamValue::Integer(value));
        }
        document.tracks[0].clips[0].effects = std::iter::once(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "color_wheels".to_owned(),
            parameters,
            keyframes: BTreeMap::new(),
        })
        .chain(extra_effects)
        .collect();
        let media = Arc::new(NoopMedia {
            thumbnail_frames: frames,
            ..NoopMedia::default()
        });
        let core = Core::for_test(document).unwrap();
        let service =
            KinewrightMcp::new(core.clone(), playback, media, ConfirmationBroker::default());
        (service, core)
    }

    /// CC5 §4.2: the statistics are measured off a hand-built coverage, so
    /// every expected value below is derived by hand rather than by the code
    /// that produced it.
    #[test]
    fn inspect_grade_matte_reports_the_cc5_coverage_statistics() {
        let coverage = matte_coverage_raster(4, 2, |x, _| match x {
            0 | 1 => 255,
            2 => 128,
            _ => 0,
        });
        let (service, _core) = matte_service(Some(coverage));

        let result = service
            .inspect_grade_matte(&InspectGradeMatteArgs {
                expected_revision: Some(TimelineRevision(0)),
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                timecode: TimeCode(10),
                include_image: None,
            })
            .unwrap();
        assert_ne!(result.is_error, Some(true));
        let structured = result.structured_content.clone().unwrap();

        let statistics = &structured["statistics"];
        assert_eq!(statistics["covered_pixel_count"], 6);
        assert_eq!(statistics["full_pixel_count"], 4);
        assert_eq!(statistics["partial_pixel_count"], 2);
        assert_eq!(statistics["total_pixel_count"], 8);
        assert_eq!(statistics["covered_basis_points"], 7_500);
        assert_eq!(statistics["weighted_by_coverage"], true);
        let histogram = statistics["coverage_histogram"].as_array().unwrap();
        assert_eq!(histogram.len(), 16);
        assert_eq!(histogram[0], 2, "the two code-0 pixels land in bucket 0");
        assert_eq!(histogram[8], 2, "the two code-128 pixels land in bucket 8");
        assert_eq!(
            histogram[15], 4,
            "the four code-255 pixels land in bucket 15"
        );
        let total = histogram
            .iter()
            .map(|count| count.as_u64().unwrap())
            .sum::<u64>();
        assert_eq!(total, 8, "the buckets cover every pixel, code 0 included");

        // CC5 §4.3's threshold is reported at the level a caller reads it.
        assert_eq!(structured["matte_threshold"], "coverage_greater_than_zero");
        assert_eq!(structured["covered_pixel_count"], 6);
        assert_eq!(structured["raster"], json!({"width": 4, "height": 2}));
        assert_eq!(structured["coverage_encoding"], "linear_coverage_u8");
        assert_eq!(structured["coverage_scale"], 255);
        assert_eq!(structured["kind"], "color_wheels");
        assert_eq!(structured["active"], true);
        assert_eq!(structured["inactive_reason"], serde_json::Value::Null);
        // CC5 §1: the two coverage concepts are named apart.
        assert_eq!(structured["surface"], "Matte (this correction)");
        assert!(
            structured["distinct_from"]
                .as_str()
                .unwrap()
                .contains("Mask (layer alpha)")
        );
        // The full 47 integers, as a compact object.
        let resolved = &structured["resolved_matte_parameters"];
        assert_eq!(resolved["matte_enabled"], 1);
        assert_eq!(resolved["matte_window_count"], 1);
        assert_eq!(resolved["matte_mix_basis_points"], 10_000);
        assert_eq!(resolved["matte_hue_width_centidegrees"], 18_000);
        assert_eq!(resolved["windows"].as_array().unwrap().len(), 1);
        assert_eq!(resolved["windows"][0]["half_width_basis_points"], 2_500);
        // Renderer provenance rides along, unchanged from the monitor proof.
        assert_eq!(structured["provenance"]["node_kind"], "color_wheels");
        assert_eq!(structured["provenance"]["window_count"], 1);
        assert_eq!(
            structured["provenance"]["render"]["render_kind"],
            "test_double"
        );

        // A PNG is attached by default and suppressed on request.
        assert_eq!(structured["image_included"], true);
        assert!(
            result
                .content
                .iter()
                .any(|block| block.as_image().is_some()),
            "include_image defaults to true"
        );
        let without = service
            .inspect_grade_matte(&InspectGradeMatteArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                timecode: TimeCode(10),
                include_image: Some(false),
            })
            .unwrap();
        assert!(
            without
                .content
                .iter()
                .all(|block| block.as_image().is_none())
        );
    }

    /// CC5 §4.1: a backend that cannot proof fails typed. It never returns a
    /// blank frame, and it never invents a coverage number.
    #[test]
    fn inspect_grade_matte_surfaces_an_unavailable_proof_as_a_typed_refusal() {
        let (service, _core) = matte_service(None);
        let result = service
            .inspect_grade_matte(&InspectGradeMatteArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                timecode: TimeCode(10),
                include_image: None,
            })
            .unwrap();

        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "matte_proof_unavailable");
        assert_eq!(structured["applied"], false);
        let details = &structured["details"];
        assert_eq!(details["field"], "effect_id");
        assert_eq!(details["observed"]["effect_id"], 1);
        assert_eq!(details["observed"]["node_kind"], "color_wheels");
        assert_eq!(details["observed"]["has_matte"], true);
        assert!(
            details["recovery_action"]
                .as_str()
                .unwrap()
                .contains("no coverage is invented here")
        );
        assert_eq!(details["resolved_matte"]["matte_enabled"], 1);
    }

    /// CC5 §2.1: `technical_lut` carries no matte, and the layer `mask` effect
    /// is a compositing alpha operation, not a colour node.
    #[test]
    fn inspect_grade_matte_refuses_nodes_that_cannot_carry_a_matte() {
        let (service, _core) = matte_service_with(
            None,
            BTreeMap::new(),
            vec![
                Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(2),
                    name: "mask".to_owned(),
                    parameters: BTreeMap::new(),
                    keyframes: BTreeMap::new(),
                },
                Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(3),
                    name: "technical_lut".to_owned(),
                    parameters: BTreeMap::from([(
                        "lut_asset_id".to_owned(),
                        ParamValue::Integer(1),
                    )]),
                    keyframes: BTreeMap::new(),
                },
            ],
        );

        let mask = service
            .inspect_grade_matte(&InspectGradeMatteArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(2),
                timecode: TimeCode(10),
                include_image: None,
            })
            .unwrap();
        let structured = mask.structured_content.unwrap();
        assert_eq!(structured["code"], "matte_effect_not_a_color_node");
        assert!(
            structured["details"]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("compositing alpha operation")
        );

        let technical = service
            .inspect_grade_matte(&InspectGradeMatteArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(3),
                timecode: TimeCode(10),
                include_image: None,
            })
            .unwrap();
        let structured = technical.structured_content.unwrap();
        assert_eq!(structured["code"], "matte_unsupported_node_kind");
        assert_eq!(structured["details"]["observed"], "technical_lut");
        assert_eq!(
            structured["details"]["allowed"],
            json!(crate::color_status::MATTE_CAPABLE_NODE_NAMES)
        );
    }

    /// MO1 R4: a disabled node has no coverage to inspect, even though it
    /// stores a matte — the refusal names re-enabling, not adding a matte.
    #[test]
    fn inspect_grade_matte_refuses_a_disabled_node() {
        let (service, _core) = matte_service_with(
            None,
            BTreeMap::new(),
            vec![Effect {
                enabled: false,
                enabled_curve: None,
                id: EffectId(4),
                name: "color_wheels".to_owned(),
                parameters: BTreeMap::from([
                    (
                        "gain_master_thousandths".to_owned(),
                        ParamValue::Integer(1_500),
                    ),
                    ("matte_enabled".to_owned(), ParamValue::Integer(1)),
                    ("matte_window_count".to_owned(), ParamValue::Integer(1)),
                ]),
                keyframes: BTreeMap::new(),
            }],
        );

        let result = service
            .inspect_grade_matte(&InspectGradeMatteArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(4),
                timecode: TimeCode(10),
                include_image: None,
            })
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "matte_node_disabled");
        assert_eq!(structured["details"]["observed"]["enabled"], false);
        assert!(
            structured["details"]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("Re-enable")
        );
    }

    /// CC5 §7: `matte_comparison` is valid only alongside `effect_id`, is
    /// mutually exclusive with `look_comparison`, and needs a node that both
    /// may carry a matte and actually does. Every check runs before any render.
    #[test]
    fn render_color_proof_validates_matte_comparison_before_rendering() {
        let (service, _core) = matte_service_with(
            None,
            BTreeMap::new(),
            vec![
                Effect {
                    enabled: true,
                    enabled_curve: None,
                    id: EffectId(3),
                    name: "color_curves".to_owned(),
                    parameters: BTreeMap::new(),
                    keyframes: BTreeMap::new(),
                },
                Effect {
                    enabled: false,
                    enabled_curve: None,
                    id: EffectId(4),
                    name: "color_wheels".to_owned(),
                    parameters: BTreeMap::from([
                        (
                            "gain_master_thousandths".to_owned(),
                            ParamValue::Integer(1_500),
                        ),
                        ("matte_enabled".to_owned(), ParamValue::Integer(1)),
                        ("matte_window_count".to_owned(), ParamValue::Integer(1)),
                    ]),
                    keyframes: BTreeMap::new(),
                },
            ],
        );
        let proof = |effect_id: Option<EffectId>,
                     matte: Option<MatteComparison>,
                     look: Option<LookComparison>| {
            service
                .render_color_proof(&RenderColorProofArgs {
                    expected_revision: TimelineRevision(0),
                    clip_id: ClipId(1),
                    timecode: TimeCode(10),
                    profile_assumption: None,
                    parameters: BTreeMap::new(),
                    effect_id,
                    look_comparison: look,
                    matte_comparison: matte,
                })
                .unwrap()
                .structured_content
                .unwrap()
        };

        let without_effect = proof(None, Some(MatteComparison::Coverage), None);
        assert_eq!(
            without_effect["code"],
            "matte_comparison_requires_effect_id"
        );
        assert_eq!(without_effect["details"]["field"], "matte_comparison");

        let both = proof(
            Some(EffectId(1)),
            Some(MatteComparison::InsideOnly),
            Some(LookComparison::Before),
        );
        assert_eq!(
            both["code"],
            "matte_comparison_conflicts_with_look_comparison"
        );
        assert!(
            both["details"]["allowed"]
                .as_str()
                .unwrap()
                .contains("exactly one")
        );

        let no_matte = proof(Some(EffectId(3)), Some(MatteComparison::OutsideOnly), None);
        assert_eq!(no_matte["code"], "matte_proof_no_matte");
        assert_eq!(no_matte["details"]["observed"]["has_matte"], false);
        assert!(
            no_matte["details"]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("plan_secondary_correction")
        );

        // MO1 R4: a disabled node that stores a matte still has no rendered
        // matte to partition, and its recovery is re-enabling.
        let disabled = proof(Some(EffectId(4)), Some(MatteComparison::Coverage), None);
        assert_eq!(disabled["code"], "matte_comparison_node_disabled");
        assert_eq!(disabled["details"]["observed"]["enabled"], false);
        assert!(
            disabled["details"]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("Re-enable")
        );
    }

    /// CC5 §7: `matte_invert` is Hold-only but keyframable, so `outside_only`
    /// must get the curve out of the way on its scratch copy — otherwise the
    /// static write is dead, the "outside" cell renders the *inside*, and the
    /// manifest says `outside_only` about a picture that is not.
    #[test]
    fn render_color_proof_outside_only_clears_a_keyframed_matte_invert_on_the_scratch_copy() {
        let (service, core) = matte_service(None);
        let Event::DocumentChanged { revision, .. } = core
            .request(Command::Do(Operation::SetEffectKeyframes {
                clip: ClipId(1),
                effect: EffectId(1),
                name: "matte_invert".to_owned(),
                curve: kinewright_core::AutomationCurve {
                    keyframes: vec![kinewright_core::Keyframe {
                        at: TimeCode(0),
                        value: 1,
                        interpolation: kinewright_core::KeyframeInterpolation::Hold,
                        tangent_in: 0,
                        tangent_out: 0,
                    }],
                },
            }))
            .unwrap()
        else {
            panic!("expected the keyframe to apply");
        };
        assert_eq!(revision, TimelineRevision(1));

        let result = service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(1),
                clip_id: ClipId(1),
                timecode: TimeCode(10),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(1)),
                look_comparison: None,
                matte_comparison: Some(MatteComparison::OutsideOnly),
            })
            .unwrap();
        let manifest = result.structured_content.unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "outside_only proof refused: {manifest}"
        );
        let comparison = &manifest["matte_comparison"];
        assert_eq!(comparison["variant"], "outside_only");
        assert_eq!(
            comparison["after_operations"],
            json!([
                {"ClearEffectKeyframes": {"clip": 1, "effect": 1, "name": "matte_invert"}},
                {"SetEffectParam": {
                    "clip": 1,
                    "effect": 1,
                    "name": "matte_invert",
                    "value": 0,
                }},
            ])
        );
        assert_eq!(comparison["cleared_keyframes"], json!(["matte_invert"]));

        // Scratch only: the live document keeps its automation untouched.
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected a document");
        };
        let effect = &document.clip(ClipId(1)).unwrap().effects[0];
        assert_eq!(
            effect.keyframes["matte_invert"].keyframes[0].value, 1,
            "the live document must still carry the curve"
        );
        assert!(!effect.parameters.contains_key("matte_invert"));

        let (plain, _) = matte_service(None);
        let plain = plain
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(10),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(1)),
                look_comparison: None,
                matte_comparison: Some(MatteComparison::OutsideOnly),
            })
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(
            plain["matte_comparison"]["cleared_keyframes"],
            json!([]),
            "a node with no matte_invert curve clears nothing"
        );
    }

    /// CC5 §7: `outside_only` renders a scratch copy with `matte_invert`
    /// toggled, and the manifest states exactly which variant it rendered.
    #[test]
    fn render_color_proof_outside_only_toggles_matte_invert_on_a_scratch_copy() {
        let (service, core) = matte_service(None);
        let result = service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(10),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(1)),
                look_comparison: None,
                matte_comparison: Some(MatteComparison::OutsideOnly),
            })
            .unwrap();
        let manifest = result.structured_content.unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "outside_only proof refused: {manifest}"
        );
        let comparison = &manifest["matte_comparison"];
        assert_eq!(comparison["variant"], "outside_only");
        assert_eq!(comparison["effect_id"], 1);
        assert_eq!(comparison["kind"], "color_wheels");
        assert!(
            comparison["after_cell"]
                .as_str()
                .unwrap()
                .contains("matte_invert toggled")
        );
        // The exact scratch operation, hand-written.
        assert_eq!(
            comparison["after_operations"],
            json!([{"SetEffectParam": {
                "clip": 1,
                "effect": 1,
                "name": "matte_invert",
                "value": 1,
            }}])
        );
        let inside = service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(10),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(1)),
                look_comparison: None,
                matte_comparison: Some(MatteComparison::InsideOnly),
            })
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(inside["matte_comparison"]["variant"], "inside_only");
        assert_eq!(inside["matte_comparison"]["after_operations"], json!([]));
        assert_eq!(inside["applied"], false);

        // Read-only: the live document never gained `matte_invert`.
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected a document");
        };
        assert_eq!(
            document.clip(ClipId(1)).unwrap().effects[0]
                .parameters
                .get("matte_invert"),
            None
        );
    }

    /// CC5 §7: `coverage` replaces the AFTER cell with the §4.1 proof image
    /// itself, and reports the measured coverage next to it.
    #[test]
    fn render_color_proof_coverage_returns_the_matte_proof_image() {
        // 320 × 180 is the fixture raster; the left third is covered.
        let coverage = matte_coverage_raster(320, 180, |x, _| u8::from(x < 106) * 255);
        let (service, _core) = matte_service(Some(coverage));
        let manifest = service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(10),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(1)),
                look_comparison: None,
                matte_comparison: Some(MatteComparison::Coverage),
            })
            .unwrap()
            .structured_content
            .unwrap();

        let comparison = &manifest["matte_comparison"];
        assert_eq!(comparison["variant"], "coverage");
        assert_eq!(comparison["coverage"]["covered_pixel_count"], 19_080);
        assert_eq!(
            comparison["coverage"]["statistics"]["covered_basis_points"],
            3_312
        );
        assert_eq!(
            comparison["coverage"]["matte_threshold"],
            "coverage_greater_than_zero"
        );
        assert_eq!(comparison["coverage"]["coverage_scale"], 255);
    }

    /// CC5 §7: a CC4 proof is byte-unchanged — no `matte_comparison` key at all
    /// when none was requested.
    #[test]
    fn render_color_proof_omits_matte_comparison_when_none_was_requested() {
        let (service, _core) = matte_service(None);
        let manifest = service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(10),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(1)),
                look_comparison: None,
                matte_comparison: None,
            })
            .unwrap()
            .structured_content
            .unwrap();
        assert!(manifest.get("matte_comparison").is_none());
    }

    /// A 320 × 180 frame carrying one 40 × 40 bright box centred on `centre`.
    ///
    /// The `box_frame` pattern from `mod tracking_tests`, at the fixture
    /// raster: a static dark background with one high-contrast subject, which
    /// is what pins a normalized SAD template match at zero displacement error.
    fn matte_box_frame(centre: [u32; 2]) -> RgbaImage {
        let (width, height) = (320_u32, 180_u32);
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        for pixel in pixels.as_chunks_mut::<4>().0.iter_mut() {
            *pixel = [48, 48, 48, 255];
        }
        for y in centre[1].saturating_sub(20)..(centre[1] + 20).min(height) {
            for x in centre[0].saturating_sub(20)..(centre[0] + 20).min(width) {
                let index = ((y * width + x) * 4) as usize;
                pixels[index..index + 4].copy_from_slice(&[235, 235, 235, 255]);
            }
        }
        RgbaImage {
            width,
            height,
            pixels,
        }
    }

    /// A 320 × 180 frame carrying one white box of half extent `half` pixels
    /// centred on `centre`, over `matte_box_frame`'s dark background.
    #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
    fn transform_box_frame(centre: [i64; 2], half: i64) -> RgbaImage {
        let (width, height) = (320_i64, 180_i64);
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        for pixel in pixels.as_chunks_mut::<4>().0.iter_mut() {
            *pixel = [48, 48, 48, 255];
        }
        for y in (centre[1] - half).max(0)..(centre[1] + half).min(height) {
            for x in (centre[0] - half).max(0)..(centre[0] + half).min(width) {
                let index = ((y * width + x) * 4) as usize;
                pixels[index..index + 4].copy_from_slice(&[235, 235, 235, 255]);
            }
        }
        RgbaImage {
            width: 320,
            height: 180,
            pixels,
        }
    }

    /// A service over the fixture's 320 × 180, 30 fps, 60-frame media clip
    /// carrying `effects`, whose analysis double answers `frames`.
    fn transform_track_service(
        effects: Vec<Effect>,
        frames: BTreeMap<TimeCode, RgbaImage>,
    ) -> (KinewrightMcp, Core) {
        let (seed, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed_document)) =
            seed.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed_document).clone();
        document.tracks[0].clips[0].effects = effects;
        let media = Arc::new(NoopMedia {
            thumbnail_frames: frames,
            ..NoopMedia::default()
        });
        let core = Core::for_test(document).unwrap();
        let service =
            KinewrightMcp::new(core.clone(), playback, media, ConfirmationBroker::default());
        (service, core)
    }

    /// CC5 §5.2's worked transform: `scale_percent 50`, `x_percent 20`,
    /// `y_percent 20`.
    ///
    /// The compositor accumulates `scale = 50 / 100 = 0.5` and
    /// `offset = 20 / 50 = 0.4` on both axes, so the shader's placement is
    /// `u_composite = 0.5·(u_layer − 0.5) + 0.4/2 + 0.5 = 0.5·u_layer + 0.45`
    /// and its inverse is `u_layer = 2·u_composite − 0.9`.
    fn half_scale_transform() -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([
                ("scale_percent".to_owned(), ParamValue::Integer(50)),
                ("x_percent".to_owned(), ParamValue::Integer(20)),
                ("y_percent".to_owned(), ParamValue::Integer(20)),
            ]),
            keyframes: BTreeMap::new(),
        }
    }

    /// A layer scale that ramps 100 → 50 percent, linearly, over frames 0..=40.
    fn keyframed_scale_transform() -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(100))]),
            keyframes: BTreeMap::from([(
                "scale_percent".to_owned(),
                AutomationCurve {
                    keyframes: vec![
                        Keyframe {
                            at: TimeCode(0),
                            value: 100,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode(40),
                            value: 50,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                    ],
                },
            )]),
        }
    }

    /// A bounded mask at `center` percent with a `size` percent region.
    fn tracking_mask_effect(center: [i64; 2], size: [i64; 2]) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "mask".to_owned(),
            parameters: BTreeMap::from([
                ("shape_token".to_owned(), ParamValue::Integer(1)),
                (
                    "center_x_percent".to_owned(),
                    ParamValue::Integer(center[0]),
                ),
                (
                    "center_y_percent".to_owned(),
                    ParamValue::Integer(center[1]),
                ),
                ("width_percent".to_owned(), ParamValue::Integer(size[0])),
                ("height_percent".to_owned(), ParamValue::Integer(size[1])),
            ]),
            keyframes: BTreeMap::new(),
        }
    }

    /// A 1:1 reframe whose focus starts at `focus` percent. The source is
    /// 320 × 180, so a 10000 bp target crops *horizontally* to a 5625 bp
    /// window and leaves the vertical axis whole.
    fn tracking_reframe_effect(focus: [i64; 2]) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(1),
            name: "reframe".to_owned(),
            parameters: BTreeMap::from([
                (
                    "target_aspect_basis_points".to_owned(),
                    ParamValue::Integer(10_000),
                ),
                ("focus_x_percent".to_owned(), ParamValue::Integer(focus[0])),
                ("focus_y_percent".to_owned(), ParamValue::Integer(focus[1])),
            ]),
            keyframes: BTreeMap::new(),
        }
    }

    /// The keyframe values one prepared curve carries, in order.
    fn curve_values(structured: &serde_json::Value, name: &str) -> Vec<i64> {
        structured["curves"][name]["keyframes"]
            .as_array()
            .unwrap_or_else(|| panic!("curve {name} must be prepared"))
            .iter()
            .map(|keyframe| keyframe["value"].as_i64().unwrap())
            .collect()
    }

    /// One field of every observation, in order.
    fn observation_values(structured: &serde_json::Value, key: &str, field: &str) -> Vec<i64> {
        structured[key]
            .as_array()
            .unwrap_or_else(|| panic!("{key} must be published"))
            .iter()
            .map(|sample| sample[field].as_i64().unwrap())
            .collect()
    }

    /// The five sample frames every test below uses: 0, 10, 20, 30, 40.
    const TRANSFORM_TRACK_SAMPLES: [i64; 5] = [0, 10, 20, 30, 40];

    fn mask_tracking_args() -> TrackMaskArgs {
        TrackMaskArgs {
            clip_id: ClipId(1),
            effect_id: EffectId(1),
            start_local_frame: Some(TimeCode(0)),
            end_local_frame: Some(TimeCode(41)),
            step_frames: Some(10),
            search_radius_percent: Some(5),
            max_width: Some(320),
        }
    }

    /// CC5 §5.2 (a): at the identity transform the written mask centres are the
    /// analytic box centre, read as a *fraction of the extent*.
    ///
    /// The subject centre is composite pixel `x = 140 + 0.8·frame`, so the
    /// samples land on 140, 148, 156, 164 and 172 of 320 and
    /// `round((pixel + 0.5) · 100 / 320)` is 44, 46, 49, 51, 54 — the analytic
    /// box centre read as a fraction of the extent. The vertical axis is static
    /// at pixel 90 of 180: `round(90.5 · 100 / 180) = 50`.
    #[test]
    fn track_mask_region_writes_layer_space_centres_at_the_identity() {
        let frames = (0..60)
            .map(|frame| {
                (
                    TimeCode(frame),
                    transform_box_frame([140 + frame * 4 / 5, 90], 5),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let (service, core) =
            transform_track_service(vec![tracking_mask_effect([44, 50], [6, 11])], frames);

        let result = service.track_mask_region(&mask_tracking_args()).unwrap();
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );

        assert_eq!(
            curve_values(&structured, "center_x_percent"),
            vec![44, 46, 49, 51, 54]
        );
        assert_eq!(
            curve_values(&structured, "center_y_percent"),
            vec![50, 50, 50, 50, 50]
        );
        // The observations carry the same layer values under both names.
        assert_eq!(
            observation_values(&structured, "observations", "center_x_percent"),
            observation_values(&structured, "observations", "layer_center_x_percent"),
        );
        for axis in ["x", "y"] {
            assert_eq!(
                observation_values(
                    &structured,
                    "observations",
                    &format!("composite_center_{axis}_percent"),
                ),
                observation_values(
                    &structured,
                    "observations",
                    &format!("layer_center_{axis}_percent"),
                ),
                "at the identity the composite provenance must equal the written layer value on {axis}",
            );
        }
        assert_eq!(structured["coordinate_space"]["samples"][0]["scale"], 1.0);
        assert_eq!(
            structured["coordinate_space"]["box_percent"],
            json!([6, 11])
        );
        assert_eq!(
            structured["coordinate_space"]["unit_to_percent"],
            "center_percent = round(u_layer * 100), clamped to 0..=100"
        );

        // Nothing is committed.
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected a document");
        };
        assert!(
            document
                .clip(ClipId(1))
                .unwrap()
                .effects
                .iter()
                .all(|effect| effect.keyframes.is_empty()),
            "track_mask_region commits nothing"
        );
    }

    /// CC5 §5.2 (b): under a static `scale 50 / x 20 / y 20` layer transform the
    /// written mask centres are the *layer*-space centres, not the composite
    /// ones the tracker measured.
    ///
    /// The subject sits at layer `u = 0.103125, 0.153125, 0.203125, 0.253125,
    /// 0.303125`, which the forward map `u_c = 0.5·u_l + 0.45` puts at composite
    /// `u = 0.5015625, 0.5265625, 0.5515625, 0.5765625, 0.6015625`, i.e. pixel
    /// centres 160, 168, 176, 184 and 192 of 320 — where the fixture draws it.
    /// Converting back with `u_l = 2·u_c − 0.9` gives 10, 15, 20, 25, 30
    /// percent. The unconverted composite reading is 50, 53, 55, 58, 60
    /// percent, so this test fails by tens of percent if the conversion is
    /// removed.
    #[test]
    fn track_mask_region_converts_the_composite_centre_into_layer_space() {
        let frames = (0..60)
            .map(|frame| {
                (
                    TimeCode(frame),
                    transform_box_frame([160 + frame * 4 / 5, 125], 5),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let (service, core) = transform_track_service(
            vec![
                half_scale_transform(),
                tracking_mask_effect([10, 49], [12, 22]),
            ],
            frames,
        );

        let result = service.track_mask_region(&mask_tracking_args()).unwrap();
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );

        // The written, layer-space curve.
        let written = curve_values(&structured, "center_x_percent");
        for (index, expected) in [10_i64, 15, 20, 25, 30].iter().enumerate() {
            assert!(
                (written[index] - expected).abs() <= 2,
                "sample {index}: wrote {} against the analytic layer {expected}",
                written[index]
            );
        }
        // 49.4444 percent of the layer, from composite pixel 125 of 180.
        for value in curve_values(&structured, "center_y_percent") {
            assert!(
                (value - 49).abs() <= 2,
                "vertical layer centre {value} against the analytic 49"
            );
        }
        let composite =
            observation_values(&structured, "observations", "composite_center_x_percent");
        assert_eq!(composite, vec![50, 53, 55, 58, 60]);
        assert_eq!(
            observation_values(&structured, "observations", "layer_center_x_percent"),
            written
        );
        assert_eq!(
            structured["coordinate_space"]["box_percent"],
            json!([6, 11])
        );
        assert_eq!(
            structured["coordinate_space"]["seed_center_percent"],
            json!([50, 70])
        );
        let samples = structured["coordinate_space"]["samples"]
            .as_array()
            .unwrap();
        assert_eq!(samples.len(), TRANSFORM_TRACK_SAMPLES.len());
        for sample in samples {
            assert_eq!(sample["scale"], 0.5);
            assert_eq!(sample["offset_x"], 0.4);
            assert_eq!(sample["offset_y"], 0.4);
        }

        let preview = &structured["prepared_edit_plan"]["preview"];
        assert_eq!(preview["operation_count"], 2);
        assert_eq!(preview["destructive_operations"], json!([]));
        assert_eq!(preview["before_clips"], preview["after_clips"]);
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected a document");
        };
        assert!(
            document
                .clip(ClipId(1))
                .unwrap()
                .effects
                .iter()
                .all(|effect| effect.keyframes.is_empty()),
            "track_mask_region commits nothing"
        );
    }

    /// CC5 §5.2 (c): a *keyframed* layer scale is converted sample by sample
    /// rather than refused.
    ///
    /// The scale ramps 100 → 50 percent over frames 0..=40, so at the samples it
    /// is 1.0, 0.875, 0.75, 0.625, 0.5 and a subject pinned at layer `u = 0.25`
    /// walks across the composite: `u_c = s·(0.25 − 0.5) + 0.5` is 0.25,
    /// 0.28125, 0.3125, 0.34375, 0.375, i.e. pixel centres 80, 90, 100, 110 and
    /// 120 of 320. Per-frame conversion recovers 25 percent at every sample; a
    /// single static transform, or none at all, would report 25, 28, 31, 34, 38.
    #[test]
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn track_mask_region_converts_a_keyframed_layer_transform_per_frame() {
        let frames = (0..60)
            .map(|frame| {
                let scale = 1.0 - 0.5 * (frame as f64) / 40.0;
                let half = (5.0 * scale).round() as i64;
                (
                    TimeCode(frame),
                    transform_box_frame([80 + frame, 90], half.max(2)),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let (service, _core) = transform_track_service(
            vec![
                keyframed_scale_transform(),
                tracking_mask_effect([25, 50], [6, 11]),
            ],
            frames,
        );

        let result = service.track_mask_region(&mask_tracking_args()).unwrap();
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );

        for (index, value) in curve_values(&structured, "center_x_percent")
            .into_iter()
            .enumerate()
        {
            assert!(
                (value - 25).abs() <= 2,
                "sample {index}: wrote {value} against the analytic layer 25"
            );
        }
        let composite =
            observation_values(&structured, "observations", "composite_center_x_percent");
        assert!(
            (composite[0] - 25).abs() <= 1,
            "the first composite reading is the seed: {composite:?}"
        );
        assert!(
            composite[4] - composite[0] >= 11,
            "the composite reading must drift as the layer shrinks: {composite:?}"
        );
        // One resolved transform per sample, and it moves.
        let samples = structured["coordinate_space"]["samples"]
            .as_array()
            .unwrap();
        assert_eq!(samples.len(), TRANSFORM_TRACK_SAMPLES.len());
        assert_eq!(samples[0]["local_frame"], 0);
        assert_eq!(samples[0]["scale"], 1.0);
        assert_eq!(samples[4]["local_frame"], 40);
        assert_eq!(samples[4]["scale"], 0.5);
        assert_eq!(structured["coordinate_space"]["per_frame_transform"], true);
    }

    /// CC5 §5.2 (d): the tracking template is the stored region *rescaled by the
    /// layer scale*, so a region that is legal in layer space can still be an
    /// illegal template on the composite — and the refusal says so.
    #[test]
    fn track_mask_region_refuses_a_template_the_layer_scale_pushes_out_of_range() {
        let frames = (0..60)
            .map(|frame| (TimeCode(frame), transform_box_frame([160, 90], 20)))
            .collect::<BTreeMap<_, _>>();
        let doubled = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(200))]),
            keyframes: BTreeMap::new(),
        };
        let (service, _core) = transform_track_service(
            vec![doubled, tracking_mask_effect([50, 50], [50, 50])],
            frames,
        );

        let result = service.track_mask_region(&mask_tracking_args()).unwrap();
        assert_eq!(result.is_error, Some(true));
        let message = result
            .content
            .iter()
            .find_map(|content| content.as_text().map(|text| text.text.clone()))
            .unwrap_or_default();
        assert!(
            message.contains("layer scale 2"),
            "the refusal must name the layer scale: {message}"
        );
        assert!(
            message.contains("100x100 percent template"),
            "the refusal must name the composite template: {message}"
        );
    }

    fn reframe_tracking_args(subject: [u8; 2], initial: [u8; 2]) -> TrackReframeArgs {
        TrackReframeArgs {
            clip_id: ClipId(1),
            effect_id: EffectId(1),
            subject_width_percent: subject[0],
            subject_height_percent: subject[1],
            initial_subject_x_percent: Some(initial[0]),
            initial_subject_y_percent: Some(initial[1]),
            minimum_focus_x_percent: None,
            maximum_focus_x_percent: None,
            minimum_focus_y_percent: None,
            maximum_focus_y_percent: None,
            focus_dead_zone_percent: Some(0),
            maximum_focus_step_percent: Some(25),
            start_local_frame: Some(TimeCode(0)),
            end_local_frame: Some(TimeCode(41)),
            step_frames: Some(10),
            search_radius_percent: Some(5),
            max_width: Some(320),
        }
    }

    /// CC5 §5.2 (a), reframe half: at the identity the planned focus is the
    /// analytic subject centre, read as a fraction of the extent.
    ///
    /// Composite pixel centres 140, 148, 156, 164 and 172 of 320 are
    /// `round((pixel + 0.5) · 10000 / 320)` = 4391, 4641, 4891, 5141, 5391 bp.
    #[test]
    fn track_reframe_subject_writes_layer_space_focus_at_the_identity() {
        let frames = (0..60)
            .map(|frame| {
                (
                    TimeCode(frame),
                    transform_box_frame([140 + frame * 4 / 5, 90], 5),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let (service, core) =
            transform_track_service(vec![tracking_reframe_effect([44, 50])], frames);

        let result = service
            .track_reframe_subject(&reframe_tracking_args([6, 11], [44, 50]))
            .unwrap();
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );

        let layer = observation_values(&structured, "subject_samples", "layer_x_basis_points");
        for (index, expected) in [4_391_i64, 4_641, 4_891, 5_141, 5_391].iter().enumerate() {
            assert!(
                (layer[index] - expected).abs() <= 200,
                "sample {index}: converted {} against the analytic {expected}",
                layer[index]
            );
        }
        assert_eq!(
            observation_values(&structured, "subject_samples", "composite_x_basis_points"),
            layer
        );
        assert_eq!(structured["coordinate_space"]["samples"][0]["scale"], 1.0);

        let focus = observation_values(&structured, "focus_keyframes", "x_basis_points");
        for (index, expected) in layer.iter().enumerate() {
            assert!(
                (focus[index] - expected).abs() <= 700,
                "sample {index}: focus {} against the subject {expected}",
                focus[index]
            );
        }

        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected a document");
        };
        assert!(
            document
                .clip(ClipId(1))
                .unwrap()
                .effects
                .iter()
                .all(|effect| effect.keyframes.is_empty()),
            "track_reframe_subject commits nothing"
        );
        assert!(
            document.markers.is_empty(),
            "the provenance marker is prepared, not committed"
        );
    }

    /// CC5 §5.2 (b), reframe half: under `scale 50 / x 20 / y 20` the planner is
    /// fed *layer*-space subject centres.
    ///
    /// The fixture draws the subject at composite pixel centres 207, 215, 223,
    /// 231 and 239 of 320, which are composite 6484, 6734, 6984, 7234 and 7484
    /// bp; `u_l = 2·u_c − 0.9` makes them layer 3969, 4469, 4969, 5469 and 5969
    /// bp. Without the conversion the planner would see the composite numbers,
    /// which are 2500 bp away.
    #[test]
    fn track_reframe_subject_converts_the_composite_centre_into_layer_space() {
        let frames = (0..60)
            .map(|frame| {
                (
                    TimeCode(frame),
                    transform_box_frame([207 + frame * 4 / 5, 125], 5),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let (service, core) = transform_track_service(
            vec![half_scale_transform(), tracking_reframe_effect([40, 49])],
            frames,
        );

        let result = service
            .track_reframe_subject(&reframe_tracking_args([12, 22], [40, 49]))
            .unwrap();
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );

        let layer = observation_values(&structured, "subject_samples", "layer_x_basis_points");
        for (index, expected) in [3_969_i64, 4_469, 4_969, 5_469, 5_969].iter().enumerate() {
            assert!(
                (layer[index] - expected).abs() <= 200,
                "sample {index}: converted {} against the analytic layer {expected}",
                layer[index]
            );
        }
        let composite =
            observation_values(&structured, "subject_samples", "composite_x_basis_points");
        for (index, expected) in [6_484_i64, 6_734, 6_984, 7_234, 7_484].iter().enumerate() {
            assert!(
                (composite[index] - expected).abs() <= 200,
                "sample {index}: composite {} against the analytic {expected}",
                composite[index]
            );
            assert!(
                (composite[index] - layer[index]).abs() > 1_400,
                "the two spaces must not coincide, or this test proves nothing"
            );
        }
        // 49.4444 percent of the layer, from composite pixel 125 of 180.
        for value in observation_values(&structured, "subject_samples", "layer_y_basis_points") {
            assert!(
                (value - 4_944).abs() <= 200,
                "vertical layer centre {value} against the analytic 4944"
            );
        }
        assert_eq!(
            structured["coordinate_space"]["box_percent"],
            json!([6, 11])
        );
        assert_eq!(
            structured["coordinate_space"]["seed_center_percent"],
            json!([65, 70])
        );
        assert_eq!(structured["coordinate_space"]["samples"][0]["scale"], 0.5);
        assert_eq!(
            structured["coordinate_space"]["samples"][0]["offset_x"],
            0.4
        );

        let focus = observation_values(&structured, "focus_keyframes", "x_basis_points");
        for (index, expected) in layer.iter().enumerate() {
            assert!(
                (focus[index] - expected).abs() <= 900,
                "sample {index}: focus {} against the layer subject {expected}",
                focus[index]
            );
        }

        // Nothing is committed: no keyframes, no provenance marker.
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected a document");
        };
        assert!(
            document
                .clip(ClipId(1))
                .unwrap()
                .effects
                .iter()
                .all(|effect| effect.keyframes.is_empty()),
            "track_reframe_subject commits nothing"
        );
        assert!(document.markers.is_empty());
    }

    /// CC5 §5.2 (d), reframe half: the subject template is rescaled by the layer
    /// scale, and a subject that maps past 75 percent of the composite is
    /// refused with both numbers named.
    #[test]
    fn track_reframe_subject_refuses_a_subject_the_layer_scale_pushes_out_of_range() {
        let frames = (0..60)
            .map(|frame| (TimeCode(frame), transform_box_frame([160, 90], 20)))
            .collect::<BTreeMap<_, _>>();
        let doubled = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(200))]),
            keyframes: BTreeMap::new(),
        };
        let (service, _core) =
            transform_track_service(vec![doubled, tracking_reframe_effect([50, 50])], frames);

        let result = service
            .track_reframe_subject(&reframe_tracking_args([60, 60], [50, 50]))
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let message = result
            .content
            .iter()
            .find_map(|content| content.as_text().map(|text| text.text.clone()))
            .unwrap_or_default();
        assert!(
            message.contains("layer scale 2"),
            "the refusal must name the layer scale: {message}"
        );
        assert!(
            message.contains("120x120 percent template"),
            "the refusal must name the composite template: {message}"
        );
    }

    /// A layer scale that ramps 100 → 200 percent, linearly, over frames 0..=40.
    ///
    /// The twin of [`keyframed_scale_transform`]: it is *legal* at the seed and
    /// illegal at the far end, which is exactly the case a seed-only template
    /// gate lets through.
    fn growing_scale_transform() -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(100))]),
            keyframes: BTreeMap::from([(
                "scale_percent".to_owned(),
                AutomationCurve {
                    keyframes: vec![
                        Keyframe {
                            at: TimeCode(0),
                            value: 100,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode(40),
                            value: 200,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                    ],
                },
            )]),
        }
    }

    /// CC5 §5.2: the provenance box is the converted layer centre bracketed by
    /// the *declared* layer subject size — never the composite template, whose
    /// size is pinned to the seed frame's scale.
    ///
    /// Worked at `scale 0.5 / x 20 / y 20`, whose inverse is
    /// `u_layer = 2·u_composite − 0.9`: composite 0.65 is layer 0.40 (4000 bp)
    /// and composite 0.695 is layer 0.49 (4900 bp). A 12 × 22 percent subject
    /// has half extents of 600 and 1100 basis points, so the box is
    /// 3400..4600 horizontally and 3800..6000 vertically — exactly 1200 and
    /// 2200 wide, which is `percent · 100`.
    #[test]
    fn layer_subject_bounds_brackets_the_declared_subject_around_the_layer_centre() {
        let transform = LayerTransform {
            scale: 0.5,
            offset_x: 0.4,
            offset_y: 0.4,
        };
        let centre = transform.composite_to_layer_unit([0.65, 0.695]);
        let bounds = layer_subject_bounds(TimeCode(7), centre, [12, 22]);

        assert_eq!(bounds.at, TimeCode(7));
        assert_eq!(bounds.left_basis_points, 3_400);
        assert_eq!(bounds.right_basis_points, 4_600);
        // The vertical pair takes the *second* declared percent, not the first.
        assert_eq!(bounds.top_basis_points, 3_800);
        assert_eq!(bounds.bottom_basis_points, 6_000);
        assert_eq!(bounds.right_basis_points - bounds.left_basis_points, 1_200);
        assert_eq!(bounds.bottom_basis_points - bounds.top_basis_points, 2_200);

        assert_eq!(tracked_box_percent(12, transform.scale), 6);
    }

    /// CC5 §5.2: a box whose edges do not land on the basis-point grid rounds
    /// **outward**, and a box that leaves the layer is clamped to `0..=10000`.
    #[test]
    fn layer_subject_bounds_rounds_outward_and_clamps_at_the_layer_edges() {
        let bounds = layer_subject_bounds(TimeCode(0), [0.396_85, 0.5], [12, 12]);
        assert_eq!(bounds.left_basis_points, 3_368);
        assert_eq!(bounds.right_basis_points, 4_569);
        assert_eq!(bounds.right_basis_points - bounds.left_basis_points, 1_201);

        let clamped = layer_subject_bounds(TimeCode(0), [0.02, 0.98], [12, 12]);
        assert_eq!(clamped.left_basis_points, 0);
        assert_eq!(clamped.right_basis_points, 800);
        assert_eq!(clamped.top_basis_points, 9_200);
        assert_eq!(clamped.bottom_basis_points, 10_000);
    }

    /// CC5 §5.2: under a keyframed scale the provenance box stays the declared
    /// subject size in *layer* basis points at every sample, and the focus
    /// curve tracks the analytic layer centre.
    ///
    /// The regression this pins: bracketing each composite centre with the
    /// *seed-frame* template and converting the corners through the
    /// *per-observation* scale inflates the box by `seed_scale / scale`. Here
    /// the scale ramps 1.0 → 0.5, so the last sample's composite box becomes
    /// more than 6000 bp in layer space against a 5625 bp delivery crop and
    /// `focus_interval_for_subject_axis` refuses with "wider than the delivery
    /// crop", even though the declared subject is 3000 bp wide.
    ///
    /// The subject is drawn at a constant composite size so the frame-to-frame
    /// template match is a pure translation; the fixture's job is to exercise
    /// the conversion, not the matcher. It sits at layer 32 percent, which is
    /// as far off centre as a 30 percent subject can sit while the *pre-fix*
    /// converted box still fits inside 0..=10000 — otherwise the old clamp
    /// hides the inflation instead of refusing.
    ///
    /// Composite pixel centres are 102, 109, 116, 123 and 130 of 320, and
    /// `u_layer = (u_composite − 0.5)/scale + 0.5` at scales 1.0, 0.875, 0.75,
    /// 0.625 and 0.5 makes them layer 3203, 3196, 3188, 3175 and 3156 bp.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn track_reframe_subject_bounds_the_declared_subject_under_a_keyframed_scale() {
        let frames = (0..60)
            .map(|frame| {
                (
                    TimeCode(frame),
                    transform_box_frame([102 + frame * 18 / 25, 90], 5),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let (service, _core) = transform_track_service(
            vec![
                keyframed_scale_transform(),
                tracking_reframe_effect([32, 50]),
            ],
            frames,
        );

        let result = service
            .track_reframe_subject(&reframe_tracking_args([30, 30], [32, 50]))
            .unwrap();
        let message = result
            .content
            .iter()
            .find_map(|content| content.as_text().map(|text| text.text.clone()))
            .unwrap_or_default();
        assert!(
            !message.contains("wider than the delivery crop"),
            "the seed-template containment bug is back: {message}"
        );
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );

        let samples = structured["subject_samples"].as_array().unwrap();
        assert_eq!(samples.len(), TRANSFORM_TRACK_SAMPLES.len());
        for (index, sample) in samples.iter().enumerate() {
            let bounds = &sample["layer_bounds_basis_points"];
            let left = bounds["left"].as_i64().unwrap();
            let right = bounds["right"].as_i64().unwrap();
            let top = bounds["top"].as_i64().unwrap();
            let bottom = bounds["bottom"].as_i64().unwrap();
            assert!(
                (3_000..=3_001).contains(&(right - left)),
                "sample {index}: horizontal box {left}..{right} is not the declared 3000 bp"
            );
            assert!(
                (3_000..=3_001).contains(&(bottom - top)),
                "sample {index}: vertical box {top}..{bottom} is not the declared 3000 bp"
            );
            let centre = sample["layer_x_basis_points"].as_i64().unwrap();
            assert!(
                (i64::midpoint(left, right) - centre).abs() <= 1,
                "sample {index}: box {left}..{right} is not centred on {centre}"
            );
        }

        let last = samples.last().unwrap();
        let composite = &last["composite_bounds_basis_points"];
        let composite_width =
            composite["right"].as_i64().unwrap() - composite["left"].as_i64().unwrap();
        let last_scale = last["layer_transform"]["scale"].as_f64().unwrap();
        assert!((last_scale - 0.5).abs() < 1e-9, "last scale {last_scale}");
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let seed_template_layer_width = (composite_width as f64 / last_scale).round() as i64;
        assert!(
            seed_template_layer_width > 5_625,
            "the pre-fix construction must be out of range, or this test proves nothing: {seed_template_layer_width}"
        );

        let layer = observation_values(&structured, "subject_samples", "layer_x_basis_points");
        let composite_centres =
            observation_values(&structured, "subject_samples", "composite_x_basis_points");
        for (index, expected) in [3_203_i64, 3_196, 3_188, 3_175, 3_156].iter().enumerate() {
            assert!(
                (layer[index] - expected).abs() <= 200,
                "sample {index}: converted {} against the analytic layer {expected}",
                layer[index]
            );
        }
        assert!(
            (composite_centres[4] - layer[4]).abs() > 700,
            "the two spaces must not coincide, or this test proves nothing: {composite_centres:?} against {layer:?}"
        );

        let focus = observation_values(&structured, "focus_keyframes", "x_basis_points");
        for (index, expected) in layer.iter().enumerate() {
            assert!(
                (focus[index] - expected).abs() <= 700,
                "sample {index}: focus {} against the layer subject {expected}",
                focus[index]
            );
        }

        let note = structured["coordinate_space"]["keyframed_transform"]
            .as_str()
            .unwrap();
        assert!(note.contains("seed frame's scale 1"), "{note}");
        assert!(note.contains("0.5 at clip-local frame 40"), "{note}");
        assert!(note.contains("1 at clip-local frame 0"), "{note}");
    }

    /// CC5 §5.2: the `1..=75` template gate is applied at the smallest and the
    /// largest resolved scale, so a ramp that is legal at the seed and illegal
    /// at the far end is refused — naming the offending frame and scale.
    #[test]
    fn track_reframe_subject_refuses_a_template_the_largest_sampled_scale_pushes_out_of_range() {
        let frames = (0..60)
            .map(|frame| (TimeCode(frame), transform_box_frame([160, 90], 20)))
            .collect::<BTreeMap<_, _>>();
        let (service, _core) = transform_track_service(
            vec![growing_scale_transform(), tracking_reframe_effect([50, 50])],
            frames,
        );

        let result = service
            .track_reframe_subject(&reframe_tracking_args([50, 50], [50, 50]))
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let message = result
            .content
            .iter()
            .find_map(|content| content.as_text().map(|text| text.text.clone()))
            .unwrap_or_default();
        assert!(
            message.contains("100x100 percent template"),
            "the refusal must name the offending template: {message}"
        );
        assert!(
            message.contains("layer scale 2"),
            "the refusal must name the offending scale: {message}"
        );
        assert!(
            message.contains("clip-local frame 40"),
            "the refusal must name the offending frame: {message}"
        );
    }

    /// The mask half of the same gate: legal at the seed, illegal at frame 40.
    #[test]
    fn track_mask_region_refuses_a_template_the_largest_sampled_scale_pushes_out_of_range() {
        let frames = (0..60)
            .map(|frame| (TimeCode(frame), transform_box_frame([160, 90], 20)))
            .collect::<BTreeMap<_, _>>();
        let (service, _core) = transform_track_service(
            vec![
                growing_scale_transform(),
                tracking_mask_effect([50, 50], [50, 50]),
            ],
            frames,
        );

        let result = service.track_mask_region(&mask_tracking_args()).unwrap();
        assert_eq!(result.is_error, Some(true));
        let message = result
            .content
            .iter()
            .find_map(|content| content.as_text().map(|text| text.text.clone()))
            .unwrap_or_default();
        assert!(
            message.contains("100x100 percent template"),
            "the refusal must name the offending template: {message}"
        );
        assert!(
            message.contains("layer scale 2 at clip-local frame 40"),
            "the refusal must name the offending frame and scale: {message}"
        );
    }

    /// CC5 §5.2: a seed whose forward map leaves the composited frame names no
    /// pixel, so the tracker refuses typed instead of clamping to the raster
    /// edge and following whatever sits in the corner.
    ///
    /// `scale_percent 100` with `x_percent 100` accumulates `offset_x = 2.0`,
    /// so `u_composite = (0.5 − 0.5)·1 + 2.0/2 + 0.5 = 1.5`.
    #[test]
    fn track_reframe_subject_refuses_a_seed_the_layer_transform_pushes_off_the_composite() {
        let frames = (0..60)
            .map(|frame| (TimeCode(frame), transform_box_frame([160, 90], 5)))
            .collect::<BTreeMap<_, _>>();
        let pushed_off = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([
                ("scale_percent".to_owned(), ParamValue::Integer(100)),
                ("x_percent".to_owned(), ParamValue::Integer(100)),
            ]),
            keyframes: BTreeMap::new(),
        };
        let (service, _core) =
            transform_track_service(vec![pushed_off, tracking_reframe_effect([50, 50])], frames);

        let result = service
            .track_reframe_subject(&reframe_tracking_args([6, 11], [50, 50]))
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.clone().unwrap();
        assert_eq!(structured["code"], "tracking_seed_outside_composite");
        let details = &structured["details"];
        assert_eq!(details["field"], json!("initial_subject_x_percent"));
        assert_eq!(details["observed"]["layer_center_unit"], json!([0.5, 0.5]));
        assert_eq!(
            details["observed"]["composite_center_unit"],
            json!([1.5, 0.5])
        );
        assert_eq!(details["observed"]["scale"], 1.0);
        assert_eq!(details["observed"]["offset_x"], 2.0);
        assert_eq!(details["observed"]["clip_local_frame"], 0);
        assert!(
            details["allowed"].as_str().unwrap().contains("0..=1"),
            "{details}"
        );
        assert!(
            details["recovery_action"]
                .as_str()
                .unwrap()
                .contains("names none"),
            "{details}"
        );
    }

    /// CC5 §5.2: `track_matte_window` refuses an off-composite seed on exactly
    /// the same terms as `track_reframe_subject`, and names the window's own
    /// stored centre — the repairable parameter — rather than `window_index`.
    ///
    /// The fixture window is the neutral one, centred at 5000 bp on both axes.
    /// `scale_percent 100` with `x_percent 100` accumulates `offset_x = 2.0`,
    /// so `u_composite = (0.5 − 0.5)·1 + 2.0/2 + 0.5 = 1.5` horizontally while
    /// the vertical axis stays at 0.5: only the horizontal parameter is named.
    #[test]
    fn track_matte_window_refuses_a_seed_the_layer_transform_pushes_off_the_composite() {
        let pushed_off = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([
                ("scale_percent".to_owned(), ParamValue::Integer(100)),
                ("x_percent".to_owned(), ParamValue::Integer(100)),
            ]),
            keyframes: BTreeMap::new(),
        };
        let frames = BTreeMap::from([
            (TimeCode(0), matte_box_frame([160, 90])),
            (TimeCode(10), matte_box_frame([160, 90])),
        ]);
        let (service, _core) = matte_track_service(frames, BTreeMap::new(), vec![pushed_off]);

        let result = service
            .track_matte_window(&TrackMatteWindowArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                window_index: 0,
                start_local_frame: Some(TimeCode(0)),
                end_local_frame: Some(TimeCode(11)),
                step_frames: Some(10),
                search_radius_percent: None,
                max_width: None,
                minimum_confidence_basis_points: None,
            })
            .unwrap();

        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.clone().unwrap();
        assert_eq!(structured["code"], "tracking_seed_outside_composite");
        let details = &structured["details"];
        // The offending *parameter*, not the selector that reached it.
        assert_eq!(
            details["field"],
            json!("matte_window0_center_x_basis_points")
        );
        // The selector is still available, as context.
        assert_eq!(details["observed"]["window_index"], 0);
        assert_eq!(details["observed"]["layer_center_unit"], json!([0.5, 0.5]));
        assert_eq!(
            details["observed"]["composite_center_unit"],
            json!([1.5, 0.5])
        );
        assert_eq!(details["observed"]["scale"], 1.0);
        assert_eq!(details["observed"]["offset_x"], 2.0);
        assert_eq!(details["observed"]["offset_y"], 0.0);
        assert_eq!(details["observed"]["clip_local_frame"], 0);
        assert!(
            details["allowed"].as_str().unwrap().contains("0..=1"),
            "{details}"
        );
        assert!(
            details["recovery_action"]
                .as_str()
                .unwrap()
                .contains("names none"),
            "{details}"
        );
    }

    /// The reframe tool writes `focus_x/y_basis_points`, so re-tracking a clip
    /// it already touched must seed from those, not from the coarse percent
    /// twin the compositor itself overrides.
    ///
    /// Mirrors `compositor.rs`'s `ReframeFocusXBasisPoints` arm: an explicitly
    /// stored basis-point focus wins, a missing one falls back to the percent,
    /// and neither leaves the seed centred.
    #[test]
    fn track_reframe_subject_seeds_from_the_stored_focus_basis_points() {
        let frames = (0..60)
            .map(|frame| (TimeCode(frame), transform_box_frame([80, 90], 5)))
            .collect::<BTreeMap<_, _>>();
        let mut reframe = tracking_reframe_effect([50, 50]);
        reframe.parameters.insert(
            "focus_x_basis_points".to_owned(),
            ParamValue::Integer(2_500),
        );
        let (service, _core) = transform_track_service(vec![reframe], frames);

        let mut args = reframe_tracking_args([6, 11], [50, 50]);
        args.initial_subject_x_percent = None;
        args.initial_subject_y_percent = None;
        let result = service.track_reframe_subject(&args).unwrap();
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );

        let initial = &structured["subject_template"]["initial_center_percent"];
        assert_eq!(
            initial["x"], 25,
            "the stored 2500 bp focus must seed at 25 percent, not the 50 percent twin"
        );
        assert_eq!(initial["y"], 50);
        assert_eq!(
            structured["coordinate_space"]["seed_center_percent"],
            json!([25, 50])
        );
    }

    /// A 320 × 180 frame of deterministic per-frame noise.
    ///
    /// Every frame is unlike every other, so a SAD template match has nothing
    /// to lock onto and the confidence gate fires.
    fn matte_noise_frame(frame: i64) -> RgbaImage {
        let (width, height) = (320_u32, 180_u32);
        let seed = u32::try_from(frame.rem_euclid(4_096)).unwrap_or(0);
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let mut hash = x.wrapping_mul(0x9E37_79B9)
                    ^ y.wrapping_mul(0x85EB_CA6B)
                    ^ seed.wrapping_mul(0xC2B2_AE35);
                hash ^= hash >> 15;
                hash = hash.wrapping_mul(0x2545_F491);
                hash ^= hash >> 13;
                let value = u8::try_from(hash & 0xFF).unwrap_or(0);
                pixels.extend_from_slice(&[value, value.wrapping_add(83), value, 255]);
            }
        }
        RgbaImage {
            width,
            height,
            pixels,
        }
    }

    /// CC5 §5.2: track one window on a synthetic moving subject and return a
    /// prepared plan of exactly two keyframe operations, committing nothing.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn track_matte_window_prepares_two_keyframe_operations_without_committing() {
        let frames = (0..=40)
            .map(|frame| {
                (
                    TimeCode(frame),
                    matte_box_frame([u32::try_from(80 + frame * 4).unwrap(), 90]),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let (service, core) = matte_track_service(
            frames,
            BTreeMap::from([("matte_window0_center_x_basis_points".to_owned(), 2_500)]),
            Vec::new(),
        );

        let result = service
            .track_matte_window(&TrackMatteWindowArgs {
                expected_revision: Some(TimelineRevision(0)),
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                window_index: 0,
                start_local_frame: Some(TimeCode(0)),
                end_local_frame: Some(TimeCode(41)),
                step_frames: Some(10),
                search_radius_percent: Some(25),
                max_width: Some(320),
                minimum_confidence_basis_points: None,
            })
            .unwrap();
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );

        // Five samples at 0, 10, 20, 30, 40.
        let observations = structured["observations"].as_array().unwrap();
        assert_eq!(observations.len(), 5);
        assert_eq!(
            observations
                .iter()
                .map(|observation| observation["local_frame"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            vec![0, 10, 20, 30, 40]
        );
        let raw = observations
            .iter()
            .map(|observation| observation["center_x_basis_points"].as_i64().unwrap())
            .collect::<Vec<_>>();
        for (index, expected) in [2_516_i64, 3_766, 5_016, 6_266, 7_516].iter().enumerate() {
            assert!(
                (raw[index] - expected).abs() <= 200,
                "sample {index}: raw {} against the analytic {expected}",
                raw[index]
            );
        }
        for observation in observations {
            assert!((observation["center_y_basis_points"].as_i64().unwrap() - 5_000).abs() <= 200);
            assert!(observation["confidence_basis_points"].as_u64().unwrap() >= 5_000);
        }

        let smoothed = structured["curves"]["matte_window0_center_x_basis_points"]["keyframes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|keyframe| keyframe["value"].as_i64().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(smoothed.len(), 5);
        assert!(
            smoothed[4] < raw[4],
            "the median filter must lag the final sample: smoothed {} against raw {}",
            smoothed[4],
            raw[4]
        );
        assert!(
            (raw[4] - smoothed[4]) <= 2 * (raw[4] - raw[3]),
            "the lag is bounded by one inter-sample displacement"
        );
        for keyframe in structured["curves"]["matte_window0_center_x_basis_points"]["keyframes"]
            .as_array()
            .unwrap()
        {
            assert_eq!(keyframe["interpolation"], "linear");
        }

        // The pinned M40 constants ride in the response.
        let stabilization = &structured["window_stabilization"];
        assert_eq!(stabilization["median_filter"], true);
        assert_eq!(stabilization["dead_zone_basis_points"], 0);
        assert_eq!(stabilization["maximum_step_basis_points"], 800);
        assert_eq!(stabilization["minimum_basis_points"], -10_000);
        assert_eq!(stabilization["maximum_basis_points"], 20_000);
        assert_eq!(stabilization["interpolation"], "Linear");

        // CC5 §5.2's conversion is stated, not inferred.
        let space = &structured["coordinate_space"];
        assert_eq!(
            space["pixel_to_basis_points"],
            "centre_bp = round((pixel + 0.5) * 10000 / extent)"
        );
        assert_eq!(
            space["composite_to_layer"],
            "u_layer = (u_composite - 0.5) / scale - (offset_x, offset_y) / (2 * scale) + 0.5"
        );
        assert_eq!(space["layer_scale"], 1.0);
        // hw = 2500 bp at scale 1 is a 50 percent template.
        assert_eq!(space["box_percent"], json!([50, 50]));

        // CC5 §5.2's provenance marker.
        let boundary = structured["tracking_boundary"].as_str().unwrap();
        assert!(boundary.contains("normalized SAD template match"));
        assert!(boundary.contains("no learned object, face, or skin detection"));
        assert!(boundary.contains("rotation_centidegrees"));

        let preview = &structured["prepared_edit_plan"]["preview"];
        assert_eq!(preview["operation_count"], 2);
        assert_eq!(preview["destructive_operations"], json!([]));
        assert_eq!(preview["expected_revision"], 0);
        assert_eq!(preview["before_clips"], preview["after_clips"]);
        assert_eq!(
            structured["parameters"],
            json!([
                "matte_window0_center_x_basis_points",
                "matte_window0_center_y_basis_points"
            ])
        );
        assert_eq!(
            structured["curves"].as_object().unwrap().len(),
            2,
            "exactly two curves are proposed"
        );
        assert_eq!(structured["applied"], false);

        // Nothing was committed: the live node still carries no automation.
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected a document");
        };
        assert!(
            document
                .clip(ClipId(1))
                .unwrap()
                .effects
                .iter()
                .all(|effect| effect.keyframes.is_empty()),
            "track_matte_window commits nothing"
        );
    }

    /// The §9.2.11 tracked shot's raster and subject, from the media recipe.
    const TRACKED_SHOT_WIDTH: u32 = 640;
    const TRACKED_SHOT_HEIGHT: u32 = 360;
    const TRACKED_SHOT_FRAMES: i64 = 100;
    const TRACKED_SHOT_FPS: i64 = 25;
    /// The white subject is 80 × 80 pixels.
    const TRACKED_SHOT_BOX: i64 = 80;
    /// §9.2.11's window half extents, in basis points of width and of height.
    const TRACKED_SHOT_HALF_WIDTH_BASIS_POINTS: i64 = 1_300;
    const TRACKED_SHOT_HALF_HEIGHT_BASIS_POINTS: i64 = 1_800;
    /// The subject's own half extents in the same units: half of the 80 px box
    /// is `40 / 640 = 625` bp of the width and `40 / 360 = 1111.1` bp of the
    /// height, which is the `625` / `1111` §9.2.11 states. The exact fraction
    /// is used on the vertical axis because it is the stricter of the two.
    const TRACKED_SHOT_SUBJECT_HALF_WIDTH_BASIS_POINTS: f64 = 625.0;
    const TRACKED_SHOT_SUBJECT_HALF_HEIGHT_BASIS_POINTS: f64 = 40.0 * 10_000.0 / 360.0;
    /// §9.2.11's derived margin budget: `1300 − 625` and `1800 − 1111`.
    const TRACKED_SHOT_MARGIN_BUDGET_X_BASIS_POINTS: f64 = 675.0;
    const TRACKED_SHOT_MARGIN_BUDGET_Y_BASIS_POINTS: f64 = 689.0;
    /// §9.2.11's tolerances: the raw observations may miss the analytic centre
    /// by 200 bp, and the smoothed curve — which pays the median filter's lag
    /// on top of that error — by 600 bp.
    const TRACKED_SHOT_RAW_TOLERANCE_BASIS_POINTS: f64 = 200.0;
    const TRACKED_SHOT_SMOOTHED_TOLERANCE_BASIS_POINTS: f64 = 600.0;
    /// The measured worst `|raw − analytic|` of the real tracker on this shot,
    /// in basis points, at samples 9 (x) and 19 (y).
    const TRACKED_SHOT_WORST_RAW_X_BASIS_POINTS: f64 = 55.0;
    const TRACKED_SHOT_WORST_RAW_Y_BASIS_POINTS: f64 = 180.888_888_888_888_7;
    /// The measured worst `|smoothed − analytic|`, both at sample 99.
    const TRACKED_SHOT_WORST_SMOOTHED_X_BASIS_POINTS: f64 = 366.75;
    const TRACKED_SHOT_WORST_SMOOTHED_Y_BASIS_POINTS: f64 = 292.0;
    /// The measured worst containment margin over all 100 frames, both at
    /// frame 99: `675 − 366.75` and `688.9 − 292`.
    const TRACKED_SHOT_WORST_MARGIN_X_BASIS_POINTS: f64 = 308.25;
    const TRACKED_SHOT_WORST_MARGIN_Y_BASIS_POINTS: f64 = 396.888_888_888_888_7;

    /// The analytic top-left corner of the subject at clip-local `frame`.
    ///
    /// The media crate generates the shot with
    /// `overlay=x='320+120*sin(2*PI*t/8)-40':y='180+60*sin(2*PI*t/8)-40'` over
    /// a solid `0x303030` 640 × 360 background at 25 fps. `overlay` exposes
    /// `t` as *time*, so `t = frame / 25`, and the realised box snaps to even
    /// pixel offsets because that clip is muxed `yuv420p`; the expectation is
    /// therefore `2·floor(edge / 2)`. Restated rather than imported:
    /// `cc5_fixtures.rs::analytic_box_corner` is `pub(crate)` to the media
    /// crate and cannot be called from here.
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    fn tracked_shot_box_corner(frame: i64) -> (i64, i64) {
        let seconds = frame as f64 / TRACKED_SHOT_FPS as f64;
        let phase = (2.0 * std::f64::consts::PI * seconds / 8.0).sin();
        let snap = |value: f64| 2 * (value / 2.0).floor() as i64;
        (
            snap(320.0 + 120.0 * phase - 40.0),
            snap(180.0 + 60.0 * phase - 40.0),
        )
    }

    /// The exact window centre, in basis points, that centres the analytic box
    /// in the window at `frame`. Kept fractional: rounding it to the integer
    /// the tool emits would hide up to half a basis point of the error this
    /// test measures.
    #[allow(clippy::cast_precision_loss)]
    fn tracked_shot_centre_basis_points(frame: i64) -> [f64; 2] {
        let (x, y) = tracked_shot_box_corner(frame);
        [
            (x + TRACKED_SHOT_BOX / 2) as f64 * 10_000.0 / f64::from(TRACKED_SHOT_WIDTH),
            (y + TRACKED_SHOT_BOX / 2) as f64 * 10_000.0 / f64::from(TRACKED_SHOT_HEIGHT),
        ]
    }

    /// One frame of the tracked shot as an RGBA thumbnail.
    ///
    /// The background is solid on purpose: §5.2's box rule makes the SAD
    /// template *window* sized rather than subject sized, and a featureless
    /// background is what pins the match on the subject instead of on some
    /// other piece of texture inside the template.
    fn tracked_shot_frame(frame: i64) -> RgbaImage {
        let (width, height) = (TRACKED_SHOT_WIDTH, TRACKED_SHOT_HEIGHT);
        let mut pixels = vec![0_u8; (width * height * 4) as usize];
        for pixel in pixels.as_chunks_mut::<4>().0.iter_mut() {
            *pixel = [0x30, 0x30, 0x30, 255];
        }
        let (left, top) = tracked_shot_box_corner(frame);
        for y in top..top + TRACKED_SHOT_BOX {
            for x in left..left + TRACKED_SHOT_BOX {
                let y = u32::try_from(y).expect("the subject stays inside the raster");
                let x = u32::try_from(x).expect("the subject stays inside the raster");
                let index = ((y * width + x) * 4) as usize;
                pixels[index..index + 4].copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        RgbaImage {
            width,
            height,
            pixels,
        }
    }

    /// A service whose only clip is the §9.2.11 tracked shot — 100 frames of
    /// 640 × 360 at 25 fps — carrying one matted `color_wheels` node whose
    /// window 0 is the contract's 1300 × 1800 bp rect, and whose analysis
    /// backend answers thumbnails with the generated frames.
    ///
    /// The window centre is left at its neutral 5000 / 5000, which *is* the
    /// analytic centre at frame 0 — the tracker seeds from the stored centre,
    /// so seeding it anywhere else would inject an error the shot does not
    /// have. The clip starts at timeline frame 0, so clip-local and project
    /// frames coincide and the thumbnail map is keyed by either.
    fn tracked_shot_service() -> (KinewrightMcp, Core) {
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("cc5-tracked-shot.mp4"),
            name: "cc5-tracked-shot".to_owned(),
            duration: TimeCode(TRACKED_SHOT_FRAMES),
            fps: Rational::new(u32::try_from(TRACKED_SHOT_FPS).unwrap(), 1).unwrap(),
            kind: MediaKind::Video,
            resolution: Some((TRACKED_SHOT_WIDTH, TRACKED_SHOT_HEIGHT)),
            source_fingerprint: MediaSourceFingerprint::default(),
            color_description: ColorDescription::default(),
            assumed_from: None,
        };
        let document = Document {
            investigator: None,
            imported_from: Vec::new(),
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: asset.id,
                    source_range: TimeCode::ZERO..TimeCode(TRACKED_SHOT_FRAMES),
                    content: ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
                    effects: vec![Effect {
                        enabled: true,
                        enabled_curve: None,
                        id: EffectId(1),
                        name: "color_wheels".to_owned(),
                        parameters: BTreeMap::from([
                            ("matte_enabled".to_owned(), ParamValue::Integer(1)),
                            ("matte_window_count".to_owned(), ParamValue::Integer(1)),
                            (
                                "matte_window0_half_width_basis_points".to_owned(),
                                ParamValue::Integer(TRACKED_SHOT_HALF_WIDTH_BASIS_POINTS),
                            ),
                            (
                                "matte_window0_half_height_basis_points".to_owned(),
                                ParamValue::Integer(TRACKED_SHOT_HALF_HEIGHT_BASIS_POINTS),
                            ),
                        ]),
                        keyframes: BTreeMap::new(),
                    }],
                    transition_in: None,
                    link: None,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                }],
            }],
            media_pool: vec![asset],
            markers: Vec::new(),
            fps: Rational::new(u32::try_from(TRACKED_SHOT_FPS).unwrap(), 1).unwrap(),
            resolution: (TRACKED_SHOT_WIDTH, TRACKED_SHOT_HEIGHT),
            duration: TimeCode(TRACKED_SHOT_FRAMES),
            color_context: kinewright_core::ColorContext::default(),
            lut_assets: Vec::new(),
        };
        let media = Arc::new(NoopMedia {
            thumbnail_frames: (0..TRACKED_SHOT_FRAMES)
                .map(|frame| (TimeCode(frame), tracked_shot_frame(frame)))
                .collect(),
            ..NoopMedia::default()
        });
        let playback: Arc<dyn Playback> = media.clone();
        let analysis: Arc<dyn Analysis> = media;
        let core = Core::for_test(document).unwrap();
        let service = KinewrightMcp::new(
            core.clone(),
            playback,
            analysis,
            ConfirmationBroker::default(),
        );
        (service, core)
    }

    /// CC5 §9.2.11, agent half. The *smoothed* curve `track_matte_window`
    /// prepares, linearly interpolated between its sample keyframes, keeps the
    /// analytic subject box inside the 1300 × 1800 bp window at **every**
    /// frame `0..=99` — not only at the 21 frames the tracker sampled.
    ///
    /// The media crate's
    /// `cc5_tracked_shot_window_contains_the_subject_at_every_frame` runs this
    /// gate against ground truth and against a *simulated* smoother; the real
    /// tool lives here, so this runs it against the curve the tool actually
    /// emitted for the same shot. Interpolation is
    /// [`AutomationCurve::value_at`], which is precisely the evaluator
    /// `Effect::evaluated_at` calls and therefore precisely the rule the media
    /// gate uses — a hand-rolled lerp here could agree with the contract and
    /// disagree with the timeline.
    #[test]
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    fn track_matte_window_smoothed_curve_contains_the_subject_at_every_frame() {
        let (service, _core) = tracked_shot_service();

        let result = service
            .track_matte_window(&TrackMatteWindowArgs {
                expected_revision: Some(TimelineRevision(0)),
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                window_index: 0,
                start_local_frame: Some(TimeCode(0)),
                end_local_frame: Some(TimeCode(TRACKED_SHOT_FRAMES)),
                step_frames: Some(5),
                search_radius_percent: Some(25),
                max_width: Some(512),
                minimum_confidence_basis_points: None,
            })
            .unwrap();
        let structured = result.structured_content.clone().unwrap();
        assert_ne!(
            result.is_error,
            Some(true),
            "tracking refused: {structured}"
        );
        assert_eq!(
            structured["coordinate_space"]["box_percent"],
            json!([26, 36])
        );
        assert_eq!(
            structured["coordinate_space"]["thumbnail"],
            json!({"width": TRACKED_SHOT_WIDTH, "height": TRACKED_SHOT_HEIGHT})
        );

        let observations = structured["observations"].as_array().unwrap();
        let sample_frames = observations
            .iter()
            .map(|observation| observation["local_frame"].as_i64().unwrap())
            .collect::<Vec<_>>();
        let expected_samples = std::iter::once(0)
            .chain((4..TRACKED_SHOT_FRAMES).step_by(5))
            .collect::<Vec<_>>();
        assert_eq!(expected_samples.len(), 21);
        assert_eq!(*expected_samples.last().unwrap(), 99);
        assert_eq!(
            sample_frames, expected_samples,
            "every sample must survive the confidence floor, at the media fixture's own frames"
        );

        let mut worst_raw = [0.0_f64; 2];
        let mut worst_raw_frame = [0_i64; 2];
        for observation in observations {
            let frame = observation["local_frame"].as_i64().unwrap();
            let analytic = tracked_shot_centre_basis_points(frame);
            for (axis, name) in [
                (0_usize, "center_x_basis_points"),
                (1, "center_y_basis_points"),
            ] {
                let observed = observation[name].as_i64().unwrap() as f64;
                let error = (observed - analytic[axis]).abs();
                assert!(
                    error <= TRACKED_SHOT_RAW_TOLERANCE_BASIS_POINTS,
                    "frame {frame}, axis {axis}: the raw observation {observed} bp misses the \
                     analytic {} bp by {error} bp, past §9.2.11's {} bp raw tolerance",
                    analytic[axis],
                    TRACKED_SHOT_RAW_TOLERANCE_BASIS_POINTS
                );
                if error > worst_raw[axis] {
                    worst_raw[axis] = error;
                    worst_raw_frame[axis] = frame;
                }
            }
            assert!(observation["confidence_basis_points"].as_u64().unwrap() >= 5_000);
        }

        let curve_for = |axis: usize| {
            let name = if axis == 0 {
                "matte_window0_center_x_basis_points"
            } else {
                "matte_window0_center_y_basis_points"
            };
            serde_json::from_value::<AutomationCurve>(structured["curves"][name].clone())
                .expect("the tool publishes ordinary automation curves")
        };
        let curves = [curve_for(0), curve_for(1)];
        let mut worst_smoothed = [0.0_f64; 2];
        let mut worst_smoothed_frame = [0_i64; 2];
        for (axis, curve) in curves.iter().enumerate() {
            curve.validate().expect("a valid curve");
            assert_eq!(
                curve
                    .keyframes
                    .iter()
                    .map(|keyframe| keyframe.at.0)
                    .collect::<Vec<_>>(),
                expected_samples,
                "axis {axis}: one keyframe per surviving sample"
            );
            for keyframe in &curve.keyframes {
                assert_eq!(keyframe.interpolation, KeyframeInterpolation::Linear);
                let analytic = tracked_shot_centre_basis_points(keyframe.at.0);
                let error = (keyframe.value as f64 - analytic[axis]).abs();
                assert!(
                    error <= TRACKED_SHOT_SMOOTHED_TOLERANCE_BASIS_POINTS,
                    "frame {}, axis {axis}: the smoothed centre {} bp misses the analytic {} bp \
                     by {error} bp, past §9.2.11's {} bp smoothed tolerance",
                    keyframe.at.0,
                    keyframe.value,
                    analytic[axis],
                    TRACKED_SHOT_SMOOTHED_TOLERANCE_BASIS_POINTS
                );
                if error > worst_smoothed[axis] {
                    worst_smoothed[axis] = error;
                    worst_smoothed_frame[axis] = keyframe.at.0;
                }
            }
        }
        assert!(
            worst_smoothed[0] > 0.0 && worst_smoothed[1] > 0.0,
            "a smoothed curve identical to ground truth would not exercise the margin budget"
        );

        let half_extent = [
            TRACKED_SHOT_HALF_WIDTH_BASIS_POINTS as f64,
            TRACKED_SHOT_HALF_HEIGHT_BASIS_POINTS as f64,
        ];
        let subject_half_extent = [
            TRACKED_SHOT_SUBJECT_HALF_WIDTH_BASIS_POINTS,
            TRACKED_SHOT_SUBJECT_HALF_HEIGHT_BASIS_POINTS,
        ];
        let budget = [
            TRACKED_SHOT_MARGIN_BUDGET_X_BASIS_POINTS,
            TRACKED_SHOT_MARGIN_BUDGET_Y_BASIS_POINTS,
        ];
        let mut worst_margin = [f64::INFINITY; 2];
        let mut worst_margin_frame = [0_i64; 2];
        let mut frames_asserted = 0_i64;
        for frame in 0..TRACKED_SHOT_FRAMES {
            let analytic = tracked_shot_centre_basis_points(frame);
            for axis in 0..2 {
                let centre = curves[axis]
                    .value_at(TimeCode(frame))
                    .expect("the curve covers the whole clip") as f64;
                let window = [centre - half_extent[axis], centre + half_extent[axis]];
                let subject = [
                    analytic[axis] - subject_half_extent[axis],
                    analytic[axis] + subject_half_extent[axis],
                ];
                assert!(
                    subject[0] >= window[0] && subject[1] <= window[1],
                    "frame {frame}, axis {axis}: the subject {subject:?} leaves the tracked \
                     window {window:?}"
                );
                let margin = (subject[0] - window[0]).min(window[1] - subject[1]);
                if margin < worst_margin[axis] {
                    worst_margin[axis] = margin;
                    worst_margin_frame[axis] = frame;
                }
            }
            frames_asserted += 1;
        }
        assert_eq!(
            frames_asserted, TRACKED_SHOT_FRAMES,
            "containment is asserted at every frame, interpolated between the 21 samples"
        );
        for axis in 0..2 {
            assert!(
                worst_margin[axis] > 0.0 && worst_margin[axis] <= budget[axis],
                "axis {axis}: the measured worst margin {} bp at frame {} must be positive and \
                 inside §9.2.11's {} bp budget",
                worst_margin[axis],
                worst_margin_frame[axis],
                budget[axis]
            );
        }
        for (label, measured, recorded, frame, expected_frame) in [
            (
                "raw_x",
                worst_raw[0],
                TRACKED_SHOT_WORST_RAW_X_BASIS_POINTS,
                worst_raw_frame[0],
                9,
            ),
            (
                "raw_y",
                worst_raw[1],
                TRACKED_SHOT_WORST_RAW_Y_BASIS_POINTS,
                worst_raw_frame[1],
                19,
            ),
            (
                "smoothed_x",
                worst_smoothed[0],
                TRACKED_SHOT_WORST_SMOOTHED_X_BASIS_POINTS,
                worst_smoothed_frame[0],
                99,
            ),
            (
                "smoothed_y",
                worst_smoothed[1],
                TRACKED_SHOT_WORST_SMOOTHED_Y_BASIS_POINTS,
                worst_smoothed_frame[1],
                99,
            ),
            (
                "margin_x",
                worst_margin[0],
                TRACKED_SHOT_WORST_MARGIN_X_BASIS_POINTS,
                worst_margin_frame[0],
                99,
            ),
            (
                "margin_y",
                worst_margin[1],
                TRACKED_SHOT_WORST_MARGIN_Y_BASIS_POINTS,
                worst_margin_frame[1],
                99,
            ),
        ] {
            assert!(
                (measured - recorded).abs() <= 1.0e-6,
                "{label}: the measured value is {measured} bp, not the recorded {recorded} bp"
            );
            assert_eq!(
                frame, expected_frame,
                "{label}: the worst frame moved from {expected_frame} to {frame}"
            );
        }
        for axis in 0..2 {
            assert!(
                worst_margin[axis] <= budget[axis] - worst_smoothed[axis] + 1.0e-6,
                "axis {axis}: a worst margin of {} bp is larger than the {} bp budget less the \
                 {} bp worst lag, which no frame can be",
                worst_margin[axis],
                budget[axis],
                worst_smoothed[axis]
            );
        }
    }

    /// CC5 §5.2: fewer than two samples above the confidence floor is the
    /// roadmap's manual fallback, reported typed with field/observed/allowed.
    #[test]
    fn track_matte_window_refuses_when_confidence_is_too_low() {
        let frames = (0..=40)
            .map(|frame| (TimeCode(frame), matte_noise_frame(frame)))
            .collect::<BTreeMap<_, _>>();
        let (service, _core) = matte_track_service(frames, BTreeMap::new(), Vec::new());

        let result = service
            .track_matte_window(&TrackMatteWindowArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                window_index: 0,
                start_local_frame: Some(TimeCode(0)),
                end_local_frame: Some(TimeCode(41)),
                step_frames: Some(10),
                search_radius_percent: Some(25),
                max_width: Some(320),
                minimum_confidence_basis_points: Some(10_000),
            })
            .unwrap();

        let structured = result.structured_content.unwrap();
        assert_eq!(
            result.is_error,
            Some(true),
            "expected a refusal: {structured}"
        );
        assert_eq!(structured["code"], "tracking_confidence_too_low");
        let details = &structured["details"];
        assert_eq!(details["field"], "minimum_confidence_basis_points");
        assert_eq!(
            details["observed"]["minimum_confidence_basis_points"],
            10_000
        );
        assert_eq!(details["allowed"], json!({"minimum_surviving_samples": 2}));
        assert!(details["observed"]["surviving_samples"].as_u64().unwrap() < 2);
        assert!(
            details["recovery_action"]
                .as_str()
                .unwrap()
                .contains("will not invent a position")
        );
    }

    /// CC5 §5.2: the composite → layer conversion is a single affine map, so a
    /// layer whose transform moves across the range is a typed refusal.
    #[test]
    fn track_matte_window_refuses_a_keyframed_layer_transform() {
        let mut transform = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(2),
            name: "transform".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        };
        transform.keyframes.insert(
            "scale_percent".to_owned(),
            AutomationCurve {
                keyframes: vec![
                    Keyframe {
                        at: TimeCode(0),
                        value: 50,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                    Keyframe {
                        at: TimeCode(40),
                        value: 100,
                        interpolation: KeyframeInterpolation::Linear,
                        tangent_in: 0,
                        tangent_out: 0,
                    },
                ],
            },
        );
        let frames = BTreeMap::from([(TimeCode(0), matte_box_frame([160, 90]))]);
        let (service, _core) = matte_track_service(frames, BTreeMap::new(), vec![transform]);

        let result = service
            .track_matte_window(&TrackMatteWindowArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                window_index: 0,
                start_local_frame: Some(TimeCode(0)),
                end_local_frame: Some(TimeCode(41)),
                step_frames: Some(10),
                search_radius_percent: None,
                max_width: None,
                minimum_confidence_basis_points: None,
            })
            .unwrap();

        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(
            structured["code"],
            "matte_track_layer_transform_unsupported"
        );
        let details = &structured["details"];
        assert_eq!(details["field"], "scale");
        assert_eq!(details["observed"]["at_first_sample"], 0.5);
        assert!(
            details["allowed"]
                .as_str()
                .unwrap()
                .contains("one value across the whole tracked range")
        );
        let recovery = details["recovery_action"].as_str().unwrap();
        assert!(
            recovery.contains("one template of one fixed size"),
            "the rationale must name the fixed template: {recovery}"
        );
        assert!(
            recovery.contains("reproducible"),
            "the rationale must name reproducibility: {recovery}"
        );
        assert!(
            !recovery.contains("single affine map"),
            "the false rationale must be gone: {recovery}"
        );
    }

    /// MO1 R4: tracking refuses a disabled node — statically, and when an
    /// `enabled_curve` disables it mid-range — naming the first dark sample.
    #[test]
    fn track_matte_window_refuses_a_disabled_node() {
        let matted = || {
            (
                "color_wheels".to_owned(),
                BTreeMap::from([
                    (
                        "gain_master_thousandths".to_owned(),
                        ParamValue::Integer(1_500),
                    ),
                    ("matte_enabled".to_owned(), ParamValue::Integer(1)),
                    ("matte_window_count".to_owned(), ParamValue::Integer(1)),
                ]),
            )
        };
        let track = |service: &KinewrightMcp, effect: EffectId| {
            service
                .track_matte_window(&TrackMatteWindowArgs {
                    expected_revision: None,
                    clip_id: ClipId(1),
                    effect_id: effect,
                    window_index: 0,
                    start_local_frame: Some(TimeCode(0)),
                    end_local_frame: Some(TimeCode(41)),
                    step_frames: Some(10),
                    search_radius_percent: None,
                    max_width: None,
                    minimum_confidence_basis_points: None,
                })
                .unwrap()
        };
        let frames = BTreeMap::from([(TimeCode(0), matte_box_frame([160, 90]))]);

        let (name, parameters) = matted();
        let (service, _core) = matte_track_service(
            frames.clone(),
            BTreeMap::new(),
            vec![Effect {
                enabled: false,
                enabled_curve: None,
                id: EffectId(2),
                name,
                parameters,
                keyframes: BTreeMap::new(),
            }],
        );
        let result = track(&service, EffectId(2));
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "matte_node_disabled");
        assert_eq!(structured["details"]["observed"]["first_disabled_frame"], 0);

        // Mid-range disable via a Hold curve: samples 0/10 pass, 20 is dark.
        let (name, parameters) = matted();
        let (service, _core) = matte_track_service(
            frames,
            BTreeMap::new(),
            vec![Effect {
                enabled: true,
                enabled_curve: Some(AutomationCurve {
                    keyframes: vec![
                        Keyframe {
                            at: TimeCode(0),
                            value: 1,
                            interpolation: KeyframeInterpolation::Hold,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode(20),
                            value: 0,
                            interpolation: KeyframeInterpolation::Hold,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                    ],
                }),
                id: EffectId(2),
                name,
                parameters,
                keyframes: BTreeMap::new(),
            }],
        );
        let result = track(&service, EffectId(2));
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "matte_node_disabled");
        assert_eq!(
            structured["details"]["observed"]["first_disabled_frame"],
            20
        );
    }

    /// CC5 §2.2: a window at index >= `matte_window_count` is stored but never
    /// rendered, so tracking it would animate geometry that affects no pixel.
    #[test]
    fn track_matte_window_refuses_a_window_past_the_active_count() {
        let frames = BTreeMap::from([(TimeCode(0), matte_box_frame([160, 90]))]);
        let (service, _core) = matte_track_service(frames, BTreeMap::new(), Vec::new());

        let result = service
            .track_matte_window(&TrackMatteWindowArgs {
                expected_revision: None,
                clip_id: ClipId(1),
                effect_id: EffectId(1),
                // The fixture node resolves `matte_window_count = 1`.
                window_index: 2,
                start_local_frame: None,
                end_local_frame: None,
                step_frames: None,
                search_radius_percent: None,
                max_width: None,
                minimum_confidence_basis_points: None,
            })
            .unwrap();

        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "matte_window_not_active");
        assert_eq!(structured["details"]["field"], "window_index");
        assert_eq!(structured["details"]["observed"], 2);
        assert_eq!(structured["details"]["allowed"]["window_count"], 1);
    }

    /// MO2 B1 fix G5: every render root now validates its document, so the
    /// tracking isolation must stay valid when the tracked clip ends before
    /// the project does.
    #[test]
    fn region_tracking_isolation_stays_a_valid_document() {
        let frames = BTreeMap::from([(TimeCode(0), matte_box_frame([160, 90]))]);
        let (service, _core) = matte_track_service(frames, BTreeMap::new(), Vec::new());
        let (_, document) = service.snapshot().unwrap();
        let mut document = (*document).clone();
        let mut longer = document.clip(ClipId(1)).unwrap().clone();
        longer.id = ClipId(99);
        longer.content = ClipContent::Solid(kinewright_core::SolidColor { r: 0, g: 0, b: 0 });
        longer.timeline_start = TimeCode::ZERO;
        longer.source_range = TimeCode::ZERO..document.duration.checked_add(TimeCode(10)).unwrap();
        let mut track = document.tracks[0].clone();
        track.id = TrackId(99);
        track.clips = vec![longer];
        document.tracks.push(track);
        document.duration = document.duration.checked_add(TimeCode(10)).unwrap();
        document.validate().unwrap();
        let isolated = tracking_isolation(&document, ClipId(1), EffectId(7));
        assert_eq!(isolated.validate(), Ok(()));
        let hidden = isolated.clip(ClipId(99)).unwrap();
        assert!(!hidden.enabled && hidden.enabled_curve.is_none());
    }

    /// CC5 §5.2: `excluded_effect` narrows the tracker's exclusion from *every*
    /// effect sharing a name to exactly the one being tracked.
    ///
    /// Two `mask` effects on one clip: tracking the first must leave the
    /// second's alpha in the tracking thumbnails, which is the correct
    /// behaviour and the delta CC5 §9.2.12 asserts.
    #[test]
    fn region_tracking_excludes_exactly_one_effect_by_id() {
        let frames = BTreeMap::from([
            (TimeCode(0), matte_box_frame([160, 90])),
            (TimeCode(10), matte_box_frame([160, 90])),
        ]);
        let masks = vec![
            Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(7),
                name: "mask".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::new(),
            },
            Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(8),
                name: "mask".to_owned(),
                parameters: BTreeMap::new(),
                keyframes: BTreeMap::new(),
            },
        ];
        let (service, _core) = matte_track_service(frames, BTreeMap::new(), masks);
        let (_, document) = service.snapshot().unwrap();

        let request = |excluded: EffectId| RegionTrackingRequest {
            document: &document,
            clip_id: ClipId(1),
            clip_timeline_start: TimeCode::ZERO,
            sample_frames: &[TimeCode(0), TimeCode(10)],
            center_percent: [50, 50],
            box_percent: [25, 25],
            search_radius_percent: 25,
            max_width: 320,
            excluded_effect: excluded,
        };
        assert!(service.track_clip_region(&request(EffectId(7))).is_ok());
        assert!(service.track_clip_region(&request(EffectId(8))).is_ok());
        // The document itself is never touched by tracking isolation.
        assert_eq!(
            document
                .clip(ClipId(1))
                .unwrap()
                .effects
                .iter()
                .filter(|effect| effect.name == "mask")
                .count(),
            2
        );
    }

    /// CC5 §2.6: a qualifier band whose low edge resolved above its high edge
    /// selects nothing, and `get_qa_report` surfaces Core's
    /// `matte_band_inverted_by_automation` issue for it.
    #[test]
    fn qa_report_surfaces_an_inverted_matte_band() {
        let (service, _core) = matte_service_with(
            None,
            BTreeMap::from([
                ("matte_qualifier_enabled".to_owned(), 1),
                ("matte_saturation_low_basis_points".to_owned(), 9_000),
                ("matte_saturation_high_basis_points".to_owned(), 1_000),
            ]),
            Vec::new(),
        );

        let report = service.qa_report().unwrap();
        let text = report.content[0].as_text().unwrap().text.clone();
        let report: serde_json::Value = serde_json::from_str(&text).unwrap();
        let issue = report["issues"]
            .as_array()
            .unwrap()
            .iter()
            .find(|issue| issue["code"] == "matte_band_inverted_by_automation")
            .unwrap_or_else(|| panic!("the inverted band must be reported: {report}"));
        assert!(
            issue["message"]
                .as_str()
                .unwrap()
                .contains("selects nothing")
        );

        // A band that is not inverted produces no issue at all.
        let (clean, _core) = matte_service_with(
            None,
            BTreeMap::from([
                ("matte_qualifier_enabled".to_owned(), 1),
                ("matte_saturation_low_basis_points".to_owned(), 1_000),
                ("matte_saturation_high_basis_points".to_owned(), 9_000),
            ]),
            Vec::new(),
        );
        let text = clean.qa_report().unwrap().content[0]
            .as_text()
            .unwrap()
            .text
            .clone();
        let clean_report: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert!(
            !clean_report["issues"]
                .as_array()
                .unwrap()
                .iter()
                .any(|issue| issue["code"] == "matte_band_inverted_by_automation")
        );
    }

    /// CC5 §7: the three matte tools are registered, read-only, and
    /// `inspect_grade_matte` is an Inspector by explicit override because the
    /// `inspect_` prefix matches no inference rule.
    ///
    /// CC6 §7 extends the same registry bookkeeping to `get_color_qc`, which
    /// needs **no** `CAPABILITY_KIND_OVERRIDES` entry because `get_` already
    /// infers `Inspector` — asserted below so the omission is a decision.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn cc5_matte_tools_are_registered_read_only_inspectors() {
        let tools = KinewrightMcp::tools().unwrap();
        let names = tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<BTreeSet<_>>();
        for name in [
            "inspect_grade_matte",
            "track_matte_window",
            "plan_secondary_correction",
            "get_color_qc",
        ] {
            assert!(names.contains(name), "missing CC5 tool {name}");
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            assert_eq!(
                tool.annotations.as_ref().unwrap().read_only_hint,
                Some(true),
                "{name} must be read-only"
            );
        }
        // IN1 §6.6: get_incidents and resolve_incident join the registry;
        // IN2 §4.1 rule 2 adds propose_fix beside them.
        assert_eq!(crate::schema::INSPECTOR_TOOL_NAMES.len(), 90);

        for name in [
            "plan_primary_correction",
            "plan_color_wheels",
            "plan_color_curves",
            "plan_creative_look",
            "plan_technical_lut",
            "plan_secondary_correction",
            "inspect_grade_matte",
            "track_matte_window",
            "track_mask_region",
            "track_reframe_subject",
            "get_color_qc",
            "get_audio_qc",
            "get_audio_repair",
            // AU4 §6.3 rule 135: both Part B planners join the same budget.
            "plan_audio_ducking",
            "plan_clip_fades",
            // AU5 §5.9 rule 117: all three Part B capabilities join it too.
            "plan_dialogue_repair",
            "capture_room_tone",
            "plan_room_tone_fill",
            // MO1 R20: the motion planner joins the same budget.
            "plan_motion",
        ] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            let description = tool.description.as_deref().unwrap_or_default();
            assert!(
                description.len() < 1_024,
                "{name} description is {} bytes, over the M36 1 KB budget",
                description.len()
            );
        }
        let secondary = tools
            .iter()
            .find(|tool| tool.name == "plan_secondary_correction")
            .unwrap();
        let secondary = secondary.description.as_deref().unwrap_or_default();
        assert!(
            !secondary.contains("matte_window{j}_*"),
            "plan_secondary_correction must not carry the full matte legend"
        );
        assert!(
            !secondary.contains("Prefer plan_secondary_correction"),
            "plan_secondary_correction must not recommend itself"
        );
        assert!(secondary.contains("details.matte_parameters"));
        for name in ["add_effect", "set_effect_param"] {
            let tool = tools.iter().find(|tool| tool.name == name).unwrap();
            assert!(
                tool.description
                    .as_deref()
                    .unwrap_or_default()
                    .contains("matte_window{j}_*"),
                "{name} must still enumerate the matte legend"
            );
        }

        let capabilities = crate::runtime::capabilities(&tools);
        let kind = |name: &str| {
            capabilities
                .iter()
                .find(|capability| capability.name == name)
                .unwrap_or_else(|| panic!("{name} must be a capability"))
                .kind
        };
        assert_eq!(
            kind("inspect_grade_matte"),
            crate::runtime::CapabilityKind::Inspector
        );
        assert_eq!(
            kind("track_matte_window"),
            crate::runtime::CapabilityKind::Inspector
        );
        assert_eq!(
            kind("plan_secondary_correction"),
            crate::runtime::CapabilityKind::Planner
        );
        // CC6 §7: `get_` infers Inspector with no override entry.
        assert_eq!(
            kind("get_color_qc"),
            crate::runtime::CapabilityKind::Inspector
        );
        let color_qc = tools
            .iter()
            .find(|tool| tool.name == "get_color_qc")
            .unwrap();
        let annotations = color_qc.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(true));
        assert_eq!(annotations.open_world_hint, Some(false));
        let schema = serde_json::to_value(color_qc.input_schema.as_ref()).unwrap();
        let properties = schema["properties"].as_object().unwrap();
        for absent in ["resolution", "proxy_sampling", "max_width"] {
            assert!(
                !properties.contains_key(absent),
                "get_color_qc must not carry {absent}"
            );
        }
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));

        assert_eq!(
            kind("get_audio_qc"),
            crate::runtime::CapabilityKind::Inspector
        );
        let audio_qc = tools
            .iter()
            .find(|tool| tool.name == "get_audio_qc")
            .unwrap();
        let annotations = audio_qc.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        let schema = serde_json::to_value(audio_qc.input_schema.as_ref()).unwrap();
        let properties = schema["properties"].as_object().unwrap();
        for present in ["expected_revision", "start_frame", "end_frame", "profile"] {
            assert!(
                properties.contains_key(present),
                "get_audio_qc must carry {present}"
            );
        }
        assert_eq!(properties.len(), 4, "{schema}");
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
        assert_eq!(
            crate::schema::INSPECTOR_TOOL_NAMES
                .iter()
                .position(|name| *name == "get_audio_qc"),
            crate::schema::INSPECTOR_TOOL_NAMES
                .iter()
                .position(|name| *name == "get_audio_spectrum")
                .map(|index| index + 1),
            "get_audio_qc is registered directly after get_audio_spectrum"
        );
    }

    fn server_production_sources() -> &'static str {
        concat!(
            include_str!("server.rs"),
            "\n",
            include_str!("server/audio_planning.rs"),
            "\n",
            include_str!("server/color_looks.rs"),
            "\n",
            include_str!("server/media_analysis.rs"),
            "\n",
            include_str!("server/schemas.rs"),
            "\n",
            include_str!("server/storyboards.rs"),
            "\n",
            include_str!("server/tracking.rs"),
        )
    }

    fn defines_constant_prefix(line: &str, prefix: &str) -> bool {
        let trimmed = line.trim_start();
        let after_vis = if let Some(rest) = trimmed.strip_prefix("pub") {
            let rest = if let Some(paren) = rest.strip_prefix('(') {
                let Some((_, after_paren)) = paren.split_once(')') else {
                    return false;
                };
                after_paren
            } else {
                rest
            };
            rest.trim_start()
        } else {
            trimmed
        };
        after_vis
            .strip_prefix("const ")
            .is_some_and(|rest| rest.trim_start().starts_with(prefix))
    }

    /// AU3 §2.3 / A2: the agent keeps no second copy of the lossy-codec
    /// headroom. The normalization planner reads core's
    /// `LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS`, the same constant the
    /// export step holds under a target's ceiling, so the two cannot drift.
    #[test]
    fn au3_the_agent_has_no_second_lossy_codec_headroom_constant() {
        let source = server_production_sources();
        let defined = source
            .lines()
            .filter(|line| defines_constant_prefix(line, "LOSSY_CODEC"))
            .collect::<Vec<_>>();
        assert!(
            defined.is_empty(),
            "server modules must not define their own headroom constant: {defined:?}"
        );
        assert!(
            source.contains("LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS"),
            "the planner reads core's constant"
        );
        assert_eq!(LOSSY_CODEC_TRUE_PEAK_HEADROOM_HUNDREDTHS, 200);
    }

    /// AU6 §13: the planner's `-6000..=3600` gain guard is media's export
    /// constants, not a second copy, so the two cannot drift.
    #[test]
    fn au6_normalization_gain_guard_is_shared_with_export() {
        let source = server_production_sources();
        let defined = source
            .lines()
            .filter(|line| defines_constant_prefix(line, "NORMALIZATION_"))
            .collect::<Vec<_>>();
        assert!(
            defined.is_empty(),
            "server modules must not define their own normalization gain constants: {defined:?}"
        );
        assert!(
            source.contains("NORMALIZATION_MINIMUM_GAIN_HUNDREDTHS"),
            "the planner reads media's minimum"
        );
        assert!(
            source.contains("NORMALIZATION_MAXIMUM_GAIN_HUNDREDTHS"),
            "the planner reads media's maximum"
        );
        assert_eq!(
            kinewright_media::NORMALIZATION_MINIMUM_GAIN_HUNDREDTHS,
            -6_000
        );
        assert_eq!(
            kinewright_media::NORMALIZATION_MAXIMUM_GAIN_HUNDREDTHS,
            3_600
        );
    }

    /// AU6 §13: `QueueExportArgs` closes like the AU5 planners.
    #[test]
    fn au6_queue_export_denies_unknown_fields() {
        let tools = KinewrightMcp::capability_tools().unwrap();
        let queue = tools
            .iter()
            .find(|tool| tool.name == "queue_export")
            .expect("queue_export is a registry capability");
        let schema = serde_json::to_value(queue.input_schema.as_ref()).unwrap();
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
    }

    /// AU3 §4.1: what the scripted `audio_qc` answers. A sub-block range is
    /// the typed refusal; a profile earns a hot, clipped, imbalanced report
    /// that raises every severity; anything else is digital silence.
    fn scripted_audio_qc(request: &AudioQcRequest) -> Result<AudioQcReport, MediaError> {
        let range = request
            .range
            .clone()
            .unwrap_or(TimeCode::ZERO..TimeCode(60));
        let sample_frames = u64::try_from(range.end.0 - range.start.0).unwrap() * 1_600;
        if sample_frames < 19_200 {
            return Err(MediaError::MixLoudnessRangeTooShort {
                sample_frames,
                required: 19_200,
            });
        }
        let target = request.profile.map(DeliveryProfile::loudness_target);
        let (master, clipping, balance) = if target.is_some() {
            (
                AudioLoudness {
                    integrated_lufs_hundredths: Some(-1_806),
                    sample_peak_dbfs_hundredths: Some(-50),
                    sample_rate: 48_000,
                    channels: 2,
                    sample_frames,
                    momentary_max_lufs_hundredths: Some(-1_790),
                    short_term_max_lufs_hundredths: None,
                    loudness_range_lu_hundredths: None,
                    true_peak_dbtp_hundredths: Some(20),
                },
                AudioClipping {
                    left: AudioChannelClipping {
                        over_full_scale_samples: 12,
                        clipped_runs: 2,
                        basis_points: 1,
                    },
                    right: AudioChannelClipping::default(),
                },
                Some(350),
            )
        } else {
            (
                AudioLoudness {
                    integrated_lufs_hundredths: None,
                    sample_peak_dbfs_hundredths: None,
                    sample_rate: 48_000,
                    channels: 2,
                    sample_frames,
                    momentary_max_lufs_hundredths: None,
                    short_term_max_lufs_hundredths: None,
                    loudness_range_lu_hundredths: None,
                    true_peak_dbtp_hundredths: None,
                },
                AudioClipping::default(),
                None,
            )
        };
        let trailing = if target.is_some() { 45 } else { 0 };
        let measurements = AudioQcMeasurements {
            master,
            channel_balance_lu_hundredths: balance,
            clipping,
            leading_silence_frames: TimeCode::ZERO,
            leading_silence_milliseconds: 0,
            trailing_silence_frames: TimeCode(trailing),
            trailing_silence_milliseconds: u64::try_from(trailing).unwrap() * 1_000 / 30,
            target,
        };
        let exceptions = audio_qc_exceptions(&measurements);
        Ok(AudioQcReport {
            range,
            master,
            channel_balance_lu_hundredths: balance,
            clipping,
            leading_silence_frames: TimeCode::ZERO,
            trailing_silence_frames: TimeCode(trailing),
            target,
            technical_pass: audio_qc_technical_pass(&exceptions),
            exceptions,
            evidence_only: true,
            provenance: AudioQcProvenance::default(),
        })
    }

    /// CC6's walk over the QC report, applied to the whole `get_audio_qc`
    /// envelope: every leaf is an integer, a bool, a string, or null.
    fn assert_integer_leaves(path: &str, value: &serde_json::Value) {
        match value {
            serde_json::Value::Number(number) => assert!(
                number.is_i64() || number.is_u64(),
                "{path} = {number} is not an integer"
            ),
            serde_json::Value::Array(items) => {
                for (index, item) in items.iter().enumerate() {
                    assert_integer_leaves(&format!("{path}[{index}]"), item);
                }
            }
            serde_json::Value::Object(map) => {
                for (key, item) in map {
                    assert_integer_leaves(&format!("{path}.{key}"), item);
                }
            }
            serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::String(_) => {
            }
        }
    }

    /// AU5 §3.9: what the scripted `audio_repair` answers — a measured
    /// 12-second range with a hum problem and a click problem, so core's four
    /// thresholds all have something to judge and the rendered text has every
    /// figure to name.
    fn scripted_audio_repair(request: &AudioRepairRequest) -> AudioRepairReport {
        let range = request
            .range
            .clone()
            .unwrap_or(TimeCode::ZERO..TimeCode(60));
        let measured = kinewright_core::AudioRepairMeasurements {
            windows: 200,
            noise_floor_dbfs_hundredths: Some(-4_800),
            signal_dbfs_hundredths: Some(-3_900),
            snr_db_hundredths: Some(900),
            hum_50_excess_db_hundredths: Some(1_150),
            hum_60_excess_db_hundredths: Some(40),
            click_count: 19,
            click_density_per_minute: 570,
        };
        AudioRepairReport {
            range,
            point: request.point,
            sample_rate: 48_000,
            sample_frames: 96_000,
            window_milliseconds: kinewright_core::REPAIR_WINDOW_MILLISECONDS,
            windows: measured.windows,
            noise_floor_dbfs_hundredths: measured.noise_floor_dbfs_hundredths,
            signal_dbfs_hundredths: measured.signal_dbfs_hundredths,
            snr_db_hundredths: measured.snr_db_hundredths,
            hum_50_excess_db_hundredths: measured.hum_50_excess_db_hundredths,
            hum_60_excess_db_hundredths: measured.hum_60_excess_db_hundredths,
            hum_50_harmonic_excess_db_hundredths: vec![800, 250, 100, 0],
            hum_60_harmonic_excess_db_hundredths: vec![40, 0, 0, 0],
            click_count: measured.click_count,
            click_density_per_minute: measured.click_density_per_minute,
            findings: kinewright_core::audio_repair_exceptions(&measured),
            evidence_only: true,
            provenance: AudioRepairProvenance::default(),
        }
    }

    /// AU5 §5.4-style fixture: a 30 fps audio track with clip A at `0..30`, a
    /// gap at `30..60` and clip B at `60..90`, plus a room-tone asset that
    /// lives in the project's room-tone store.
    fn au5b_fill_document() -> Document {
        let dialogue = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("dialogue.wav"),
            name: "dialogue".to_owned(),
            duration: TimeCode(300),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let room_tone = MediaAsset {
            remote_locator: None,
            id: AssetId(2),
            path: PathBuf::from("/p/show.kinewright-assets/room-tone/abc.wav"),
            name: "Room tone — dialogue".to_owned(),
            duration: TimeCode(60),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let clip = |id: u64, at: i64| Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: AssetId(1),
            source_range: TimeCode::ZERO..TimeCode(30),
            content: ClipContent::Media,
            timeline_start: TimeCode(at),
            effects: Vec::new(),
            transition_in: None,
            link: None,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
        };
        Document {
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Audio,
                name: None,
                sync_lock: true,
                clips: vec![clip(1, 0), clip(2, 60)],
            }],
            media_pool: vec![dialogue, room_tone],
            duration: TimeCode(90),
            ..Document::default()
        }
    }

    fn au5b_service(document: Document, analysis: Arc<dyn Analysis>) -> KinewrightMcp {
        let core = Core::for_test(document).unwrap();
        let playback: Arc<dyn Playback> = Arc::new(NoopMedia::default());
        KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default())
    }

    /// AU5 §5.5 / B7: `plan_room_tone_fill`'s per-gap contract.
    ///
    /// The interior gap is filled from one tile of the 60-frame sample, the
    /// row carries `{start, end, tiles, skipped_reason}`, a gap under
    /// `minimum_gap_frames` is skipped with a reason rather than failing the
    /// plan, the tile cap is a skip and not a panic, and `deny_unknown_fields`
    /// refuses a misspelled knob.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn au5_plan_room_tone_fill_reports_every_gap_and_never_fails_the_plan() {
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia::default());
        let service = au5b_service(au5b_fill_document(), analysis);
        let call = |arguments: serde_json::Value| {
            service.call_blocking(
                CallToolRequestParams::new("plan_room_tone_fill")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
        };

        let planned = call(json!({"track": 1})).unwrap();
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(planned.is_error, Some(false), "{body}");
        assert_eq!(
            body["gaps"],
            json!([{"start": 30, "end": 60, "tiles": 1, "skipped_reason": null}]),
            "the interior gap is one 30-frame tile of the 60-frame sample; the TRAILING gap after \
             frame 90 is not a gap at all: {body}"
        );
        assert_eq!(body["tiles"], 1);
        assert_eq!(body["asset_id"], 2);
        assert!(body["prepared_edit_plan"]["plan_id"].is_u64(), "{body}");
        let again = call(json!({"track": 1})).unwrap();
        let again = again.structured_content.as_ref().unwrap();
        assert_eq!(again["timeline_revision"], 0, "{again}");
        assert_eq!(again["gaps"], body["gaps"], "{again}");

        let skipped = call(json!({"track": 1, "minimum_gap_frames": 31})).unwrap();
        let body = skipped.structured_content.as_ref().unwrap();
        assert_eq!(skipped.is_error, Some(false), "{body}");
        assert_eq!(body["gaps"][0]["tiles"], 0);
        assert_eq!(
            body["gaps"][0]["skipped_reason"],
            "gap of 30 project frames is under minimum_gap_frames 31"
        );
        assert_eq!(body["prepared_edit_plan"], serde_json::Value::Null);
        assert!(
            skipped.content[0]
                .as_text()
                .unwrap()
                .text
                .starts_with("nothing to propose: every one of the 1 gap(s)"),
            "{skipped:?}"
        );

        // The tile cap is a per-gap reason too, naming the cap.
        let capped =
            call(json!({"track": 1, "maximum_tiles": 1, "range": {"start": 0, "end": 90}}))
                .unwrap();
        let body = capped.structured_content.as_ref().unwrap();
        assert_eq!(body["gaps"][0]["tiles"], 1, "{body}");

        // Rule 103's `range` restricts and clamps, `plan_audio_ducking`'s way.
        let clamped = call(json!({"track": 1, "range": {"start": 40, "end": 60}})).unwrap();
        let body = clamped.structured_content.as_ref().unwrap();
        assert_eq!(body["gaps"][0]["start"], 40, "{body}");
        assert_eq!(body["gaps"][0]["end"], 60, "{body}");

        // `deny_unknown_fields`, and the two named refusals.
        assert!(call(json!({"track": 1, "minimum_gap": 2})).is_err());
        let unknown_track = call(json!({"track": 9})).unwrap();
        assert_eq!(
            unknown_track.content[0].as_text().unwrap().text,
            "track 9 does not exist"
        );
    }

    /// AU5 §5.3 rule 95 / B5: a gap longer than the sample **tiles**, and one
    /// that would need more tiles than `maximum_tiles` is skipped with a reason
    /// naming the cap rather than tiled without bound.
    #[test]
    fn au5_plan_room_tone_fill_tiles_a_long_gap_and_caps_it() {
        let mut document = au5b_fill_document();
        // A 90-frame gap from the 60-frame sample: two tiles, 60 then 30.
        document.tracks[0].clips[1].timeline_start = TimeCode(120);
        document.duration = TimeCode(150);
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia::default());
        let service = au5b_service(document, analysis);
        let call = |arguments: serde_json::Value| {
            service.call_blocking(
                CallToolRequestParams::new("plan_room_tone_fill")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
        };
        let planned = call(json!({"track": 1})).unwrap();
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(planned.is_error, Some(false), "{body}");
        assert_eq!(
            body["gaps"],
            json!([{"start": 30, "end": 120, "tiles": 2, "skipped_reason": null}]),
            "{body}"
        );
        assert_eq!(body["tiles"], 2);
        let plan_id = PreparedPlanId(body["prepared_edit_plan"]["plan_id"].as_u64().unwrap());
        let plan = service
            .prepared_plans
            .lock()
            .unwrap()
            .get(plan_id)
            .expect("the prepared plan is still stored");
        let starts = plan
            .operations
            .iter()
            .map(|operation| match operation {
                Operation::AddClip { at, source, .. } => (at.0, source.start.0, source.end.0),
                other => panic!("a fill is AddClip only, not {other:?}"),
            })
            .collect::<Vec<_>>();
        assert_eq!(starts, [(30, 0, 60), (90, 0, 30)], "{starts:?}");

        let capped = call(json!({"track": 1, "maximum_tiles": 1})).unwrap();
        let body = capped.structured_content.as_ref().unwrap();
        assert_eq!(capped.is_error, Some(false), "{body}");
        assert_eq!(body["gaps"][0]["tiles"], 0, "{body}");
        assert_eq!(
            body["gaps"][0]["skipped_reason"],
            "gap of 90 project frames needs more than maximum_tiles 1 tiles of the 60 project \
             frame room-tone asset",
            "{body}"
        );
        assert_eq!(body["prepared_edit_plan"], serde_json::Value::Null);
    }

    /// AU5 §0 R119 / pass-2 finding 2: each `TimeMappingError` kind gets its
    /// own sentence, pinned **directly** rather than only through the two the
    /// planner can reach.
    ///
    /// The app carries a byte-identical `room_tone_skip_reason` behind its
    /// `Room tone` button and pins the same three sentences; two copies of one
    /// wording is exactly the drift R85 exists to catch, and until the trio
    /// moves into core beside `covering_source_range_for_project_duration`
    /// these two tests are what hold them together.
    #[test]
    fn au5_room_tone_skip_reason_gives_each_mapping_refusal_its_own_sentence() {
        let source = Rational::new(30, 1).unwrap();
        let project = Rational::new(25, 1).unwrap();
        let inexact = room_tone_skip_reason(
            TimeCode(7),
            source,
            project,
            &kinewright_core::TimeMappingError::InexactDuration {
                source_start: 0,
                project_duration: 7,
            },
        );
        assert_eq!(
            inexact,
            "gap of 7 project frames has no exact source range at 30/1 / 25/1"
        );

        let uncoverable = room_tone_skip_reason(
            TimeCode(7),
            source,
            project,
            &kinewright_core::TimeMappingError::NoCoveringSourceRange {
                project_duration: 7,
                source_duration: 60,
            },
        );
        assert_eq!(
            uncoverable,
            "gap of 7 project frames has no exact source range at 30/1 / 25/1 that also carries \
             its sample frames within the 60-source-frame room-tone asset"
        );

        // The one refusal whose answer really is "record more room tone".
        let too_short = room_tone_skip_reason(
            TimeCode(7),
            source,
            project,
            &kinewright_core::TimeMappingError::SourceTooShortToCover {
                project_duration: 7,
                source_duration: 5,
                minimum_source_frames: 9,
            },
        );
        assert_eq!(
            too_short,
            "gap of 7 project frames needs at least 9 source frames of room tone at 30/1 / 25/1, \
             and this asset carries only 5"
        );

        // And the wildcard is a real sentence too, not a `Debug` dump.
        let other = room_tone_skip_reason(
            TimeCode(7),
            source,
            project,
            &kinewright_core::TimeMappingError::Overflow,
        );
        assert_eq!(
            other,
            "gap of 7 project frames has no usable source range at 30/1 / 25/1: \
             frame-rate conversion overflowed"
        );

        for (left, right) in [
            (&inexact, &uncoverable),
            (&inexact, &too_short),
            (&uncoverable, &too_short),
            (&inexact, &other),
        ] {
            assert_ne!(left, right, "each kind must read differently");
        }
    }

    /// AU5 §0 R119: the per-gap reason carries **which** way core refused.
    ///
    /// The three `TimeMappingError` kinds are three different pieces of advice,
    /// and collapsing them into one sentence about exact source ranges is what
    /// hid an NTSC project getting no fill at all: "these rates cannot express
    /// this span" is a rate problem, "no phase covers it inside this asset" is
    /// a supply problem at these rates, and only the third is answered by
    /// recording more room tone.
    #[test]
    fn au5_plan_room_tone_fill_names_which_way_the_source_range_failed() {
        let reason = |project_fps: Rational, gap_end: i64, asset_frames: i64| {
            let mut document = au5b_fill_document();
            document.fps = project_fps;
            document.media_pool[1].duration = TimeCode(asset_frames);
            document.tracks[0].clips[0].source_range = TimeCode::ZERO..TimeCode(5);
            document.tracks[0].clips[1].timeline_start = TimeCode(gap_end);
            let tail = map_source_range_to_project(
                TimeCode::ZERO..TimeCode(30),
                document.media_pool[0].fps,
                project_fps,
            )
            .unwrap();
            document.duration = TimeCode(gap_end + tail.0);
            let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia::default());
            let service = au5b_service(document, analysis);
            let planned = service
                .call_blocking(
                    CallToolRequestParams::new("plan_room_tone_fill")
                        .with_arguments(json!({"track": 1}).as_object().unwrap().clone()),
                )
                .unwrap();
            planned.structured_content.as_ref().unwrap()["gaps"][0]["skipped_reason"]
                .as_str()
                .unwrap_or_default()
                .to_owned()
        };

        let unrepresentable = reason(Rational::new(60, 1).unwrap(), 17, 60);
        assert_eq!(
            unrepresentable,
            "gap of 7 project frames has no exact source range at 30/1 / 60/1; 1 tile(s) covered \
             all but its last 1 project frame(s)"
        );

        let uncoverable = reason(Rational::new(30_000, 1_001).unwrap(), 40, 60);
        assert_eq!(
            uncoverable,
            "gap of 35 project frames has no exact source range at 30/1 / 30000/1001 that also \
             carries its sample frames within the 60-source-frame room-tone asset"
        );
        assert_ne!(
            unrepresentable, uncoverable,
            "R119: the two refusals must be distinguishable"
        );
    }

    /// AU5 §5.5 / B7: a project with no room-tone asset is refused **by
    /// name**, never by silently tiling the first audio asset it finds.
    #[test]
    fn au5_plan_room_tone_fill_names_a_missing_room_tone_asset() {
        let mut document = au5b_fill_document();
        document.media_pool.retain(|asset| asset.id == AssetId(1));
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia::default());
        let service = au5b_service(document, analysis);
        let refused = service
            .call_blocking(
                CallToolRequestParams::new("plan_room_tone_fill")
                    .with_arguments(json!({"track": 1}).as_object().unwrap().clone()),
            )
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(
            refused.content[0].as_text().unwrap().text,
            "the project has no registered room-tone asset; capture one with capture_room_tone \
             first, or name an existing asset with asset_id"
        );
    }

    /// AU5 §5.3 rule 97 / B6: the 60 fps arm — a gap with no exact source
    /// range is skipped with rule 97's reason while the rest of the plan
    /// commits, and it is never written one frame long into a `ClipOverlap`.
    #[test]
    fn au5_plan_room_tone_fill_skips_a_gap_with_no_exact_source_range() {
        let mut document = au5b_fill_document();
        document.fps = Rational::new(60, 1).unwrap();
        document.tracks[0].clips[0].source_range = TimeCode::ZERO..TimeCode(5);
        document.tracks[0].clips[1].timeline_start = TimeCode(17);
        let mut third = document.tracks[0].clips[0].clone();
        third.id = ClipId(3);
        third.timeline_start = TimeCode(83);
        document.tracks[0].clips.push(third);
        document.duration = TimeCode(93);
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia::default());
        let service = au5b_service(document, analysis);
        let planned = service
            .call_blocking(
                CallToolRequestParams::new("plan_room_tone_fill")
                    .with_arguments(json!({"track": 1}).as_object().unwrap().clone()),
            )
            .unwrap();
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(planned.is_error, Some(false), "{body}");
        assert_eq!(
            body["gaps"],
            json!([
                {
                    "start": 10,
                    "end": 17,
                    "tiles": 0,
                    "skipped_reason":
                        "gap of 7 project frames has no exact source range at 30/1 / 60/1; \
                         1 tile(s) covered all but its last 1 project frame(s)"
                },
                {"start": 77, "end": 83, "tiles": 1, "skipped_reason": null},
            ]),
            "{body}"
        );
        assert_eq!(body["tiles"], 1, "{body}");
        assert!(body["prepared_edit_plan"]["plan_id"].is_u64(), "{body}");
        assert!(
            planned.content[0]
                .as_text()
                .unwrap()
                .text
                .starts_with("prepared 1 room tone clip(s) filling 1 gap(s)"),
            "{planned:?}"
        );
    }

    /// AU5 §5.3 rule 97 / §0 R96 / B6: the **25 fps** arm — a 7-frame gap
    /// filled from the 30 fps audio-only asset, whose tile is the *covering*
    /// source range core chooses rather than one hard-coded at frame 0.
    ///
    /// `map_frames(8, 30, 25) = round(40/6) = 7`, so `0..8` is exact in project
    /// frames — and 640 sample frames short of what the gap demands, because
    /// the mixer maps source samples to project samples one for one. The
    /// planner must therefore ship one of the phases that covers, and the
    /// assertion is against core's shared helper rather than against a literal,
    /// so the agent's fill and media's seam lane cannot disagree about which
    /// range that is.
    #[test]
    fn au5_plan_room_tone_fill_takes_its_tile_from_the_covering_source_range() {
        let mut document = au5b_fill_document();
        document.fps = Rational::new(25, 1).unwrap();
        document.tracks[0].clips[1].timeline_start = TimeCode(32);
        document.duration = TimeCode(57);
        let asset = document.media_pool[1].clone();
        let expected = kinewright_core::covering_source_range_for_project_duration(
            TimeCode(7),
            asset.fps,
            document.fps,
            asset.duration,
            ROOM_TONE_FILL_SAMPLE_RATE,
        )
        .expect("a 7-frame gap has a covering range at 30 -> 25");
        assert_ne!(
            expected.start,
            TimeCode::ZERO,
            "the point of R96 is that phase 0 is NOT the answer here"
        );

        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia::default());
        let service = au5b_service(document.clone(), analysis);
        let planned = service
            .call_blocking(
                CallToolRequestParams::new("plan_room_tone_fill")
                    .with_arguments(json!({"track": 1}).as_object().unwrap().clone()),
            )
            .unwrap();
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(planned.is_error, Some(false), "{body}");
        assert_eq!(
            body["gaps"],
            json!([{"start": 25, "end": 32, "tiles": 1, "skipped_reason": null}]),
            "{body}"
        );
        let plan_id = PreparedPlanId(body["prepared_edit_plan"]["plan_id"].as_u64().unwrap());
        let plan = service
            .prepared_plans
            .lock()
            .unwrap()
            .get(plan_id)
            .expect("the prepared plan is still stored");
        assert_eq!(plan.operations.len(), 1, "{:?}", plan.operations);
        let Operation::AddClip {
            track,
            asset: filled,
            at,
            source,
        } = plan.operations[0].clone()
        else {
            panic!("a fill is one AddClip: {:?}", plan.operations);
        };
        assert_eq!(track, TrackId(1));
        assert_eq!(filled, asset.id);
        assert_eq!(at, TimeCode(25));
        assert_eq!(
            source, expected,
            "the tile must be core's covering range, phase and all"
        );
        // Rule 97: and it must still be exactly the gap long.
        let clip = room_tone_fill_clip(&asset, at, source);
        assert_eq!(document.clip_duration(&clip).unwrap(), TimeCode(7));
    }

    /// AU5 §5.6: the fixture the repair planner's in-crate lanes drive — one
    /// 300-frame audio track with a 30-frame silence span on it.
    fn au5b_repair_document() -> Document {
        let mut document = au5b_fill_document();
        document.media_pool.retain(|asset| asset.id == AssetId(1));
        document.tracks[0].clips = vec![Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(1),
            asset: AssetId(1),
            source_range: TimeCode::ZERO..TimeCode(300),
            content: ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
        }];
        document.duration = TimeCode(300);
        document
    }

    /// AU5 §5.6: a scripted analysis that answers a HIGHER SNR once the
    /// document carries a repair node, so rule 106's measured loop has both
    /// its outcomes.
    ///
    /// `gain` is the hundredths of a dB the repair is scripted to buy.
    /// AU5 §0 R113 / F1: what each `Analysis::audio_repair` call was asked —
    /// the mix point, and how many buses the document it was handed already
    /// carried.
    type RepairCalls = Arc<Mutex<Vec<(MixSpectrumPoint, usize)>>>;

    fn au5b_repair_analysis(gain: i32, ready: bool) -> Arc<dyn Analysis> {
        au5b_repair_analysis_recording(gain, ready).0
    }

    fn au5b_repair_analysis_recording(gain: i32, ready: bool) -> (Arc<dyn Analysis>, RepairCalls) {
        let calls: RepairCalls = Arc::new(Mutex::new(Vec::new()));
        let recorder = Arc::clone(&calls);
        let analysis: Arc<dyn Analysis> = au5b_repair_analysis_with(gain, ready, recorder);
        (analysis, calls)
    }

    fn au5b_repair_analysis_with(gain: i32, ready: bool, calls: RepairCalls) -> Arc<dyn Analysis> {
        Arc::new(NoopMedia {
            silence_ready: if ready {
                [AssetId(1)].into_iter().collect()
            } else {
                BTreeSet::new()
            },
            timeline_silences: vec![TimelineSilenceSpan {
                asset: AssetId(1),
                track: TrackId(1),
                clip: ClipId(1),
                source_start: TimeCode::ZERO,
                source_end: TimeCode(30),
                project_start: TimeCode::ZERO,
                project_end: TimeCode(30),
            }],
            mix_noise_profile: Some(Box::new(|_document, request| {
                Ok(kinewright_core::NoiseProfileReport {
                    range: request
                        .range
                        .clone()
                        .unwrap_or(TimeCode::ZERO..TimeCode(30)),
                    point: request.point,
                    sample_rate: 48_000,
                    sample_frames: 48_000,
                    windows: 22,
                    bands: [-500; kinewright_core::NOISE_PROFILE_BAND_COUNT],
                })
            })),
            audio_repair: Some(Box::new(move |document, request| {
                calls
                    .lock()
                    .unwrap()
                    .push((request.point, document.audio_mix.buses.len()));
                let repaired = document
                    .audio_mix
                    .buses
                    .iter()
                    .flat_map(|bus| &bus.effects)
                    .any(|effect| is_au5_repair_node(&effect.name));
                let snr = if repaired { 2_000 + gain } else { 2_000 };
                Ok(AudioRepairReport {
                    range: request
                        .range
                        .clone()
                        .unwrap_or(TimeCode::ZERO..TimeCode(300)),
                    point: request.point,
                    sample_rate: 48_000,
                    sample_frames: 480_000,
                    window_milliseconds: kinewright_core::REPAIR_WINDOW_MILLISECONDS,
                    windows: 1_000,
                    noise_floor_dbfs_hundredths: Some(-4_800),
                    signal_dbfs_hundredths: Some(-2_800 + snr - 2_000),
                    snr_db_hundredths: Some(snr),
                    hum_50_excess_db_hundredths: Some(300),
                    hum_60_excess_db_hundredths: Some(900),
                    hum_50_harmonic_excess_db_hundredths: vec![300, 0, 0, 0],
                    hum_60_harmonic_excess_db_hundredths: vec![900, 0, 0, 0],
                    click_count: 0,
                    click_density_per_minute: 0,
                    findings: Vec::new(),
                    evidence_only: true,
                    provenance: AudioRepairProvenance::default(),
                })
            })),
            ..NoopMedia::default()
        })
    }

    /// AU5 §5.6 / B8: the chain `plan_dialogue_repair` builds.
    ///
    /// Rule 108's three nodes in signal order at the HEAD of the bus, with
    /// rule 108's parameters, `chain_lookahead_milliseconds == 15`, the
    /// learned profile written into all 31 rows, and the mains frequency
    /// defaulted to whichever measured excess is larger.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn au5_plan_dialogue_repair_builds_the_measured_chain_at_the_head_of_the_bus() {
        let (analysis, calls) = au5b_repair_analysis_recording(400, true);
        let service = au5b_service(au5b_repair_document(), analysis);
        let call = |arguments: serde_json::Value| {
            service.call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
        };
        let planned = call(json!({"tracks": [1]})).unwrap();
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(planned.is_error, Some(false), "{body}");
        assert_eq!(
            body["repair_prefix"],
            json!(["audio_denoise", "audio_hum_removal", "audio_declick"]),
            "{body}"
        );
        assert_eq!(body["chain_lookahead_milliseconds"], 15, "{body}");
        assert_eq!(
            body["repair_prefix_lookahead_milliseconds"], 15,
            "12 of denoise plus 3 of de-click; hum declares none: {body}"
        );
        assert_eq!(body["reused_existing_bus"], false);
        // Rule 105: the default fundamental is the LARGER measured excess.
        assert_eq!(body["hum_fundamental_hertz"], 60, "{body}");
        assert_eq!(body["reduction_tenth_db"], 120, "the named-const default");
        assert_eq!(body["minimum_snr_gain_db_hundredths"], 100);
        assert_eq!(body["measured"]["before_snr_db_hundredths"], 2_000);
        assert_eq!(body["measured"]["after_snr_db_hundredths"], 2_400);
        assert_eq!(body["measured"]["snr_gain_db_hundredths"], 400);
        assert_eq!(
            body["learn_range"],
            json!({"track": 1, "start_frame": 0, "end_frame": 30}),
            "the profile is learned over the longest silence span: {body}"
        );
        assert_eq!(
            body["profile_bands_tenth_db"].as_array().unwrap().len(),
            kinewright_core::NOISE_PROFILE_BAND_COUNT
        );

        let observed = calls.lock().unwrap().clone();
        assert_eq!(observed.len(), 2, "{observed:?}");
        let bus_id = kinewright_core::AudioBusId(body["audio_bus"].as_u64().unwrap());
        assert_eq!(
            observed,
            vec![
                (MixSpectrumPoint::Bus(bus_id), 1),
                (MixSpectrumPoint::Bus(bus_id), 1)
            ],
            "before and after must be one point on two documents that differ only by the prefix"
        );

        assert!(call(json!({"tracks": [1], "reduction_tenth_dbs": 200})).is_err());
        assert!(call(json!({"tracks": [1], "minimum_snr_gain": 100})).is_err());

        // The bus itself, out of the prepared plan's own preview document.
        let bus = au5b_prepared_bus(&service, body);
        assert_eq!(
            bus.effects
                .iter()
                .map(|effect| effect.name.as_str())
                .collect::<Vec<_>>(),
            ["audio_denoise", "audio_hum_removal", "audio_declick"]
        );
        assert_eq!(
            kinewright_core::chain_lookahead_milliseconds(&bus.effects),
            15
        );
        let denoise = &bus.effects[0];
        assert_eq!(
            denoise.static_integer_parameter("reduction_tenth_db"),
            Some(120)
        );
        assert_eq!(
            denoise.static_integer_parameter("lookahead_milliseconds"),
            Some(12)
        );
        for name in kinewright_core::NOISE_PROFILE_PARAMETER_NAMES {
            assert_eq!(
                denoise.static_integer_parameter(name),
                Some(-500),
                "{name} must carry the learned band"
            );
        }
        assert!(
            denoise.keyframes.is_empty(),
            "static_audio_effect writes no keyframes"
        );
        let hum = &bus.effects[1];
        for (parameter, value) in [
            ("fundamental_hertz", 60),
            ("harmonic_count", 3),
            ("depth_tenth_db", -300),
            ("notch_q_hundredths", 1_200),
        ] {
            assert_eq!(
                hum.static_integer_parameter(parameter),
                Some(value),
                "{parameter}"
            );
        }
        let declick = &bus.effects[2];
        for (parameter, value) in [
            ("max_click_milliseconds", 1),
            ("detector_threshold_tenth_db", 240),
            ("lookahead_milliseconds", 3),
        ] {
            assert_eq!(
                declick.static_integer_parameter(parameter),
                Some(value),
                "{parameter}"
            );
        }
    }

    /// The `UpsertAudioBus` one prepared repair plan carries.
    fn au5b_prepared_bus(service: &KinewrightMcp, body: &serde_json::Value) -> AudioBus {
        let plan_id = PreparedPlanId(body["prepared_edit_plan"]["plan_id"].as_u64().unwrap());
        let plan = service
            .prepared_plans
            .lock()
            .unwrap()
            .get(plan_id)
            .expect("the prepared plan is still stored");
        assert_eq!(plan.operations.len(), 1, "{:?}", plan.operations);
        match plan.operations.into_iter().next().unwrap() {
            Operation::UpsertAudioBus { bus } => bus,
            other => panic!("the repair plan is one UpsertAudioBus, not {other:?}"),
        }
    }

    /// AU5 §5.6 / B8: an existing bus is REUSED with its effects preserved,
    /// the prefix goes at the head, `replace: false` refuses a prefix that is
    /// already there, and a chain that would exceed the 20 ms budget is
    /// refused by name before `UpsertAudioBus` can fail inside a plan.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn au5_plan_dialogue_repair_reuses_a_bus_and_refuses_by_name() {
        let mut document = au5b_repair_document();
        document.audio_mix.buses.push(AudioBus {
            id: kinewright_core::AudioBusId(4),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(1)],
            gain_tenth_db: -20,
            effects: vec![static_audio_effect(
                EffectId(9),
                "audio_compressor",
                &[("threshold_tenth_db", -120), ("ratio_hundredths", 300)],
            )],
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        });
        let service = au5b_service(document.clone(), au5b_repair_analysis(400, true));
        let call = |arguments: serde_json::Value| {
            service.call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
        };
        let planned = call(json!({"tracks": [1]})).unwrap();
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(planned.is_error, Some(false), "{body}");
        assert_eq!(body["reused_existing_bus"], true, "{body}");
        assert_eq!(body["audio_bus"], 4, "{body}");
        assert_eq!(body["carried_effects"], json!(["audio_compressor"]));
        let bus = au5b_prepared_bus(&service, body);
        assert_eq!(
            bus.effects
                .iter()
                .map(|effect| effect.name.as_str())
                .collect::<Vec<_>>(),
            [
                "audio_denoise",
                "audio_hum_removal",
                "audio_declick",
                "audio_compressor"
            ],
            "the prefix goes at the HEAD and the existing chain is preserved"
        );
        assert_eq!(bus.name, "Dialogue", "the bus keeps its own name");
        assert_eq!(bus.gain_tenth_db, -20, "and its own fader");
        assert_eq!(
            bus.effects
                .iter()
                .map(|effect| effect.id.0)
                .collect::<Vec<_>>(),
            [10, 11, 12, 9],
            "the prefix allocates from one past the document's highest audio effect id, and the \
             carried node keeps its own"
        );

        // Rule 109: a bus carrying MORE tracks than were asked for keeps its own routing.
        let mut wider = document.clone();
        wider.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        });
        wider.audio_mix.buses[0].tracks = vec![TrackId(1), TrackId(2)];
        let service = au5b_service(wider, au5b_repair_analysis(400, true));
        let planned = service
            .call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair")
                    .with_arguments(json!({"tracks": [1]}).as_object().unwrap().clone()),
            )
            .unwrap();
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(planned.is_error, Some(false), "{body}");
        assert_eq!(body["tracks"], json!([1]), "{body}");
        assert_eq!(body["audio_bus_tracks"], json!([1, 2]), "{body}");
        assert_eq!(
            au5b_prepared_bus(&service, body).tracks,
            vec![TrackId(1), TrackId(2)]
        );

        let mut replaced = document.clone();
        replaced.audio_mix.buses[0].effects.insert(
            0,
            static_audio_effect(
                EffectId(8),
                "audio_declick",
                &[("max_click_milliseconds", 1)],
            ),
        );
        let service = au5b_service(replaced.clone(), au5b_repair_analysis(400, true));
        let refused = service
            .call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair")
                    .with_arguments(json!({"tracks": [1]}).as_object().unwrap().clone()),
            )
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(
            refused.content[0].as_text().unwrap().text,
            "audio bus 4 (Dialogue) already carries an AU5 repair prefix (audio_declick); pass \
             replace true to rebuild it"
        );
        let rebuilt = service
            .call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair").with_arguments(
                    json!({"tracks": [1], "replace": true})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        let body = rebuilt.structured_content.as_ref().unwrap();
        assert_eq!(rebuilt.is_error, Some(false), "{body}");
        assert_eq!(body["carried_effects"], json!(["audio_compressor"]));

        let mut heavy = document;
        heavy.audio_mix.buses[0].effects = vec![static_audio_effect(
            EffectId(9),
            "audio_true_peak_limiter",
            &[("lookahead_milliseconds", 8)],
        )];
        let service = au5b_service(heavy, au5b_repair_analysis(400, true));
        let refused = service
            .call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair")
                    .with_arguments(json!({"tracks": [1]}).as_object().unwrap().clone()),
            )
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(
            refused.content[0].as_text().unwrap().text,
            "audio bus 4 already declares 8 ms of lookahead and this repair prefix declares 15 \
             more, which is over the 20 ms chain budget"
        );
    }

    /// AU5 §5.6 rule 106 / B10: the measured refusal, which is the
    /// deliverable — as tool text naming BOTH numbers and the direction of
    /// the percentile bias, never a protocol error, and never a prepared plan.
    #[test]
    fn au5_plan_dialogue_repair_refuses_when_it_cannot_measure_an_improvement() {
        let service = au5b_service(au5b_repair_document(), au5b_repair_analysis(40, true));
        let refused = service
            .call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair")
                    .with_arguments(json!({"tracks": [1]}).as_object().unwrap().clone()),
            )
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        assert!(refused.structured_content.is_none(), "{refused:?}");
        let text = &refused.content[0].as_text().unwrap().text;
        assert!(text.contains("gain of 40 hundredths of a dB"), "{text}");
        assert!(
            text.contains("minimum_snr_gain_db_hundredths 100"),
            "both numbers, not one: {text}"
        );
        assert!(
            text.contains("HIGHER floor and therefore a LOWER gain"),
            "rule 21's bias direction: {text}"
        );
        let planned = service
            .call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair").with_arguments(
                    json!({"tracks": [1], "minimum_snr_gain_db_hundredths": 40})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
    }

    /// AU5 §5.6 rule 107 / B9: the readiness gate's two arms are **different
    /// strings**.
    ///
    /// "not analysed yet" is a wait; "no span is long enough" is a material
    /// problem, and an agent that cannot tell them apart retries the one it
    /// should give up on.
    #[test]
    fn au5_plan_dialogue_repair_separates_not_ready_from_no_long_enough_span() {
        let pending = au5b_service(au5b_repair_document(), au5b_repair_analysis(400, false));
        let refused = pending
            .call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair")
                    .with_arguments(json!({"tracks": [1]}).as_object().unwrap().clone()),
            )
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        let not_ready = refused.content[0].as_text().unwrap().text.clone();
        assert!(
            not_ready.contains("silence analysis is not ready"),
            "B9: the assertion is `contains`, because the real message names the asset: {not_ready}"
        );

        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia {
            silence_ready: [AssetId(1)].into_iter().collect(),
            timeline_silences: vec![TimelineSilenceSpan {
                asset: AssetId(1),
                track: TrackId(1),
                clip: ClipId(1),
                source_start: TimeCode::ZERO,
                source_end: TimeCode(14),
                project_start: TimeCode::ZERO,
                project_end: TimeCode(14),
            }],
            ..NoopMedia::default()
        });
        let short = au5b_service(au5b_repair_document(), analysis);
        let refused = short
            .call_blocking(
                CallToolRequestParams::new("plan_dialogue_repair")
                    .with_arguments(json!({"tracks": [1]}).as_object().unwrap().clone()),
            )
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        let too_short = refused.content[0].as_text().unwrap().text.clone();
        assert!(
            too_short.contains("no silence span reaches 469 ms"),
            "{too_short}"
        );
        assert_ne!(
            not_ready, too_short,
            "the two refusals must be distinguishable"
        );
        assert_eq!(
            repair_minimum_learn_project_frames(Rational::new(30, 1).unwrap()),
            15
        );
    }

    /// AU5 §5.9 rule 117 / B12: the three Part B capabilities are registered
    /// with the kinds their names infer, and each carries its load-bearing
    /// clause in the FIRST sentence — the only part `get_capability` and
    /// `search_capabilities` publish.
    #[test]
    fn au5_part_b_capabilities_are_registered_with_their_inferred_kinds() {
        let tools = KinewrightMcp::tools().unwrap();
        let capabilities = crate::runtime::capabilities(&tools);
        let kind = |name: &str| {
            capabilities
                .iter()
                .find(|capability| capability.name == name)
                .unwrap_or_else(|| panic!("{name} must be a capability"))
                .kind
        };
        assert_eq!(kind("plan_dialogue_repair"), CapabilityKind::Planner);
        assert_eq!(kind("plan_room_tone_fill"), CapabilityKind::Planner);
        assert_eq!(kind("capture_room_tone"), CapabilityKind::Action);

        let description = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("{name} is registered"))
                .description
                .clone()
                .unwrap_or_else(|| panic!("{name} carries a description"))
                .to_string()
        };
        let repair = crate::runtime::first_sentence(&description("plan_dialogue_repair"));
        assert!(repair.contains("REFUSE"), "{repair}");
        assert!(
            repair.contains("minimum_snr_gain_db_hundredths"),
            "{repair}"
        );
        assert!(
            repair.contains("higher floor and a lower gain"),
            "rule 21's bias direction is load-bearing: {repair}"
        );
        let fill = crate::runtime::first_sentence(&description("plan_room_tone_fill"));
        assert!(fill.contains("leading and interior gaps"), "{fill}");
        assert!(fill.contains("never the trailing one"), "{fill}");
        assert!(fill.contains("instead of failing the whole plan"), "{fill}");
        let capture = crate::runtime::first_sentence(&description("capture_room_tone"));
        assert!(capture.contains("WRITES BYTES"), "{capture}");
        assert!(capture.contains("confirmation"), "{capture}");

        let annotations = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .annotations
                .clone()
                .unwrap()
        };
        assert_eq!(annotations("capture_room_tone").read_only_hint, Some(false));
        assert_eq!(
            annotations("capture_room_tone").destructive_hint,
            Some(true)
        );
        assert_eq!(
            annotations("plan_dialogue_repair").read_only_hint,
            Some(true)
        );
        assert_eq!(
            annotations("plan_room_tone_fill").read_only_hint,
            Some(true)
        );
    }

    /// AU5 §5.8 rule 115 / B2: every `capture_room_tone` refusal that fires
    /// before a byte is read, in the structured envelope `import_lut_asset`
    /// uses.
    ///
    /// The unsaved-project arm short-circuits ahead of the argument checks, so
    /// the four that follow it need a service whose project path is set (F5) —
    /// without one they were unreachable and the doc comment claimed coverage
    /// the test did not have. None of these arms reaches the confirmation, the
    /// decoder or the store.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn au5_capture_room_tone_refuses_in_the_import_envelope() {
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia::default());
        let service = au5b_service(au5b_repair_document(), analysis);
        let call = |arguments: serde_json::Value| {
            service
                .call_blocking(
                    CallToolRequestParams::new("capture_room_tone")
                        .with_arguments(arguments.as_object().unwrap().clone()),
                )
                .unwrap()
        };
        let unsaved = call(json!({
            "expected_revision": 0,
            "asset_id": 1,
            "source_start_frame": 0,
            "source_end_frame": 30
        }));
        assert_eq!(unsaved.is_error, Some(true));
        let body = unsaved.structured_content.as_ref().unwrap();
        assert_eq!(body["code"], "project_not_saved", "{body}");
        assert_eq!(body["applied"], false);

        let stale = call(json!({
            "expected_revision": 7,
            "asset_id": 1,
            "source_start_frame": 0,
            "source_end_frame": 30
        }));
        assert_eq!(
            stale.structured_content.as_ref().unwrap()["code"],
            "revision_conflict"
        );

        assert!(
            service
                .call_blocking(
                    CallToolRequestParams::new("capture_room_tone").with_arguments(
                        json!({"asset_id": 1, "source_start_frame": 0, "source_end_frame": 30})
                            .as_object()
                            .unwrap()
                            .clone()
                    )
                )
                .is_err()
        );
        // `deny_unknown_fields`: a misspelled optional is refused, not ignored.
        assert!(
            service
                .call_blocking(
                    CallToolRequestParams::new("capture_room_tone").with_arguments(
                        json!({
                            "expected_revision": 0,
                            "asset_id": 1,
                            "source_start_frame": 0,
                            "source_end_frame": 30,
                            "nmae": "x"
                        })
                        .as_object()
                        .unwrap()
                        .clone()
                    )
                )
                .is_err()
        );

        let mut document = au5b_repair_document();
        document.media_pool.push(MediaAsset {
            remote_locator: None,
            id: AssetId(10),
            path: PathBuf::from("long.wav"),
            name: "two minutes".to_owned(),
            duration: TimeCode(3_600),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Audio,
            resolution: None,
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        });
        document.media_pool.push(MediaAsset {
            remote_locator: None,
            id: AssetId(9),
            path: PathBuf::from("silent.mp4"),
            name: "picture only".to_owned(),
            duration: TimeCode(300),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Video,
            resolution: Some((320, 180)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        });
        let core = Core::for_test(document).unwrap();
        let playback: Arc<dyn Playback> = Arc::new(NoopMedia::default());
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia::default());
        let saved = KinewrightMcp::configured(
            core,
            playback,
            analysis,
            None,
            ConfirmationBroker::default(),
            true,
            Arc::new(RwLock::new(Some(PathBuf::from(
                "/tmp/kinewright-au5b/show.kinewright",
            )))),
            Arc::new(RwLock::new(IncidentLog::default())),
        );
        let call = |arguments: serde_json::Value| {
            saved
                .call_blocking(
                    CallToolRequestParams::new("capture_room_tone")
                        .with_arguments(arguments.as_object().unwrap().clone()),
                )
                .unwrap()
        };
        let refusal_code = |result: &CallToolResult| {
            result.structured_content.as_ref().unwrap()["code"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let unknown = call(json!({
            "expected_revision": 0,
            "asset_id": 77,
            "source_start_frame": 0,
            "source_end_frame": 30
        }));
        assert_eq!(unknown.is_error, Some(true));
        assert_eq!(refusal_code(&unknown), "unknown_asset", "{unknown:?}");

        for (label, from, to) in [
            ("inverted", 30, 10),
            ("empty", 30, 30),
            ("past the asset", 0, 301),
            ("negative", -1, 30),
        ] {
            let refused = call(json!({
                "expected_revision": 0,
                "asset_id": 1,
                "source_start_frame": from,
                "source_end_frame": to
            }));
            assert_eq!(refused.is_error, Some(true), "{label}");
            assert_eq!(refusal_code(&refused), "invalid_source_range", "{label}");
        }

        let long = call(json!({
            "expected_revision": 0,
            "asset_id": 10,
            "source_start_frame": 0,
            "source_end_frame": 2_400
        }));
        assert_eq!(long.is_error, Some(true));
        assert_eq!(
            refusal_code(&long),
            "room_tone_capture_too_long",
            "{long:?}"
        );
        assert_eq!(
            long.structured_content.as_ref().unwrap()["message"],
            "source frames 0..2400 are 80000 ms of room tone, over the 60000 ms cap",
            "{long:?}"
        );

        let silent = call(json!({
            "expected_revision": 0,
            "asset_id": 9,
            "source_start_frame": 0,
            "source_end_frame": 30
        }));
        assert_eq!(silent.is_error, Some(true));
        assert_eq!(refusal_code(&silent), "no_audio_stream", "{silent:?}");
    }

    /// AU5 §4.1 / A15 through a scripted analysis: the stale-revision
    /// envelope, the inverted-range and two-point refusal texts, the closed
    /// argument schema, the two-key envelope with every leaf an integer, the
    /// three core findings in the text, and a revision that never moves.
    ///
    /// The scripted double is what makes this a pin on the *agent*: the
    /// numbers are chosen so all three `Warning` findings fire at once, which
    /// no fixture conveniently does.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn au5_get_audio_repair_refuses_typed_and_publishes_integer_evidence() {
        let (core, playback, _) = fixture();
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia {
            audio_repair: Some(Box::new(|_document, request| {
                Ok(scripted_audio_repair(request))
            })),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let call = |arguments: serde_json::Value| {
            service.call_blocking(
                CallToolRequestParams::new("get_audio_repair")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
        };

        // A stale revision is the uniform envelope, refused before measuring.
        let stale = call(json!({"expected_revision": 7})).unwrap();
        assert_eq!(stale.is_error, Some(true));
        let body = stale.structured_content.as_ref().unwrap();
        assert_eq!(body["code"], "stale_revision");
        assert_eq!(body["applied"], false);
        assert_eq!(body["evidence_only"], true);
        assert_eq!(body["details"]["expected_revision"], 7);
        assert_eq!(body["details"]["actual_revision"], 0);

        // The range rule, as text, with either bound alone filling the other.
        let inverted = call(json!({"start_frame": 30, "end_frame": 10})).unwrap();
        assert_eq!(inverted.is_error, Some(true));
        assert_eq!(
            inverted.content[0].as_text().unwrap().text,
            "get_audio_repair needs start_frame < end_frame; got 30..10"
        );
        assert!(inverted.structured_content.is_none());
        let filled = call(json!({"end_frame": 30})).unwrap();
        assert_eq!(filled.is_error, Some(false), "{filled:?}");
        assert_eq!(
            filled.structured_content.as_ref().unwrap()["report"]["range"],
            json!({"start": 0, "end": 30}),
            "an omitted start_frame fills from zero"
        );

        // The point rule, as text.
        let both = call(json!({"track": 1, "bus": 1})).unwrap();
        assert_eq!(both.is_error, Some(true));
        assert_eq!(
            both.content[0].as_text().unwrap().text,
            "get_audio_repair takes at most one of track and bus"
        );

        // `deny_unknown_fields`: a misspelling is malformed, not ignored.
        assert!(call(json!({"resolution": "proxy"})).is_err());
        assert!(call(json!({"start_fram": 0})).is_err());

        // The published measurement: exactly two keys, all-integer leaves.
        let measured = call(json!({})).unwrap();
        assert_eq!(measured.is_error, Some(false), "{measured:?}");
        let body = measured.structured_content.as_ref().unwrap();
        let mut keys = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["report", "timeline_revision"],
            "AU5 §4.1: the envelope is the report and the revision, nothing else"
        );
        assert_eq!(body["timeline_revision"], 0);
        assert_eq!(body["report"]["evidence_only"], true);
        assert!(
            body["report"].get("export_ready").is_none(),
            "an evidence report never gates an export"
        );
        assert_integer_leaves("envelope", body);

        let text = &measured.content[0].as_text().unwrap().text;
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                "audio_repair range=0..60 point=master sample_rate=48000 sample_frames=96000 window=10ms windows=200",
                "noise_floor=-4800 signal=-3900 snr=900 in dBFS hundredths; the floor is the 10th-percentile 10 ms window and the signal the 90th, not a detected silence, so continuous speech reads a higher floor and a lower snr",
                "hum_50=1150 harmonics=[800,250,100,0] hum_60=40 harmonics=[40,0,0,0] in dB hundredths over the sixth-octave shoulders, summed over four harmonics",
                "clicks=19 density=570 a minute evidence_only=true",
                "finding Warning click_density_high click_density_per_minute observed=570 allowed=<= 30",
                "finding Warning low_signal_to_noise snr_db_hundredths observed=900 allowed=>= 1200",
                "finding Warning mains_hum_present hum_50_excess_db_hundredths observed=1150 allowed=<= 600",
            ],
            "{text}"
        );
        assert!(!text.contains('"'), "{text}");

        // A typed short-range refusal is re-spelled with both frame counts.
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia {
            audio_repair: Some(Box::new(|_document, _request| {
                Err(MediaError::MixLoudnessRangeTooShort {
                    sample_frames: 1_600,
                    required: 4_800,
                })
            })),
            ..NoopMedia::default()
        });
        let (core, playback, _) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let short = service
            .call_blocking(CallToolRequestParams::new("get_audio_repair"))
            .unwrap();
        assert_eq!(short.is_error, Some(true), "{short:?}");
        assert_eq!(
            short.content[0].as_text().unwrap().text,
            "get_audio_repair needs at least 4800 sample frames to measure; got 1600"
        );
    }

    /// AU3 §4.1 / A14, A15 through a scripted analysis: the stale-revision
    /// envelope, the inverted-range and sub-block refusal texts, the closed
    /// argument schema, the silent report's `integrated: null` with its lone
    /// `audio_silent` warning, the profile's target and every exception
    /// severity in the text, the fixed assumptions ending with the boundary,
    /// an all-integer envelope, and a revision that never moves.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn au3_get_audio_qc_refuses_typed_and_publishes_integer_evidence() {
        let (core, playback, _) = fixture();
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia {
            audio_qc: Some(Box::new(scripted_audio_qc)),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let call = |arguments: serde_json::Value| {
            service.call_blocking(
                CallToolRequestParams::new("get_audio_qc")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
        };

        // A stale revision is the uniform envelope, refused before measuring.
        let stale = call(json!({"expected_revision": 7})).unwrap();
        assert_eq!(stale.is_error, Some(true));
        let body = stale.structured_content.as_ref().unwrap();
        assert_eq!(body["code"], "stale_revision");
        assert_eq!(body["applied"], false);
        assert_eq!(body["evidence_only"], true);
        assert_eq!(body["details"]["expected_revision"], 7);
        assert_eq!(body["details"]["actual_revision"], 0);

        // An inverted range is refused rather than clamped, as text.
        let inverted = call(json!({"start_frame": 30, "end_frame": 10})).unwrap();
        assert_eq!(inverted.is_error, Some(true));
        assert_eq!(
            inverted.content[0].as_text().unwrap().text,
            "get_audio_qc needs start_frame < end_frame; got 30..10"
        );
        assert!(inverted.structured_content.is_none());

        for arguments in [
            json!({"start_frame": 0, "end_frame": 1}),
            json!({"end_frame": 1}),
            json!({"start_frame": 59}),
        ] {
            let short = call(arguments.clone()).unwrap();
            assert_eq!(short.is_error, Some(true), "{arguments}");
            assert_eq!(
                short.content[0].as_text().unwrap().text,
                "get_audio_qc needs at least one 400 ms gating block (19200 sample frames); got 1600",
                "{arguments}"
            );
        }

        assert!(call(json!({"resolution": "proxy"})).is_err());
        assert!(call(json!({"range": {"start": 0, "end": 30}})).is_err());

        let silent = call(json!({})).unwrap();
        assert_eq!(silent.is_error, Some(false), "{silent:?}");
        let body = silent.structured_content.as_ref().unwrap();
        let mut keys = body
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "applied",
                "assumptions",
                "evidence_only",
                "exceptions",
                "report",
                "timeline_revision"
            ],
            "CC6's envelope minus stage and full_resolution"
        );
        assert_eq!(body["timeline_revision"], 0);
        assert_eq!(body["evidence_only"], true);
        assert_eq!(body["applied"], false);
        assert_eq!(body["report"]["evidence_only"], true);
        assert!(body["report"]["master"]["integrated_lufs_hundredths"].is_null());
        assert!(body["report"]["master"]["true_peak_dbtp_hundredths"].is_null());
        assert_eq!(body["report"]["technical_pass"], true);
        assert!(body["report"]["target"].is_null());
        let exceptions = body["exceptions"].as_array().unwrap();
        assert_eq!(exceptions.len(), 1, "{exceptions:?}");
        assert_eq!(exceptions[0]["code"], "audio_silent");
        assert_eq!(exceptions[0]["severity"], "warning");
        assert_eq!(body["exceptions"], body["report"]["exceptions"]);
        assert_eq!(body["assumptions"].as_array().unwrap().len(), 4);
        assert_integer_leaves("envelope", body);
        let text = &silent.content[0].as_text().unwrap().text;
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(
            lines,
            [
                "audio_qc range=0..60 profile=none target=none±none ceiling=none technical_pass=true",
                "master lufs=none momentary_max=none short_term_max=none lra=none true_peak=none peak=none frames=96000",
                "balance=none clipping L samples=0 runs=0 bp=0 R samples=0 runs=0 bp=0 leading_silence=0 trailing_silence=0",
                "exception Warning audio_silent integrated_lufs_hundredths observed=none allowed=> -7000",
            ]
        );

        let judged = call(json!({"profile": "youtube1080p"})).unwrap();
        assert_eq!(judged.is_error, Some(false), "{judged:?}");
        let body = judged.structured_content.as_ref().unwrap();
        assert_eq!(
            body["report"]["target"],
            serde_json::to_value(STREAMING_PLATFORM_TARGET).unwrap()
        );
        assert_eq!(
            body["report"]["target"]["integrated_lufs_hundredths"],
            -1_400
        );
        assert_eq!(body["report"]["technical_pass"], false);
        let codes = body["exceptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|exception| exception["code"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>();
        assert_eq!(
            codes,
            [
                "audio_clipping",
                "audio_true_peak_over_ceiling",
                "audio_channel_imbalance",
                "audio_loudness_out_of_tolerance",
                "audio_trailing_silence",
            ],
            "severity desc, code asc"
        );
        assert_integer_leaves("envelope", body);
        let assumptions = body["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|assumption| assumption.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(assumptions.len(), 5, "{assumptions:#?}");
        assert!(assumptions[0].starts_with("Measured at 48 kHz stereo"));
        assert!(assumptions[3].contains("get_delivery_profiles"));
        assert!(
            assumptions[4].ends_with("technical_pass is not export_ready."),
            "{assumptions:#?}"
        );
        let text = &judged.content[0].as_text().unwrap().text;
        let lines = text.lines().collect::<Vec<_>>();
        assert_eq!(
            lines[..3],
            [
                "audio_qc range=0..60 profile=youtube_1080p target=-1400±100 ceiling=-100 technical_pass=false",
                "master lufs=-1806 momentary_max=-1790 short_term_max=none lra=none true_peak=20 peak=-50 frames=96000",
                "balance=350 clipping L samples=12 runs=2 bp=1 R samples=0 runs=0 bp=0 leading_silence=0 trailing_silence=45",
            ]
        );
        assert_eq!(
            lines[3],
            "exception Error audio_clipping clipping.left.clipped_runs observed=2 allowed=0"
        );
        assert_eq!(
            lines[4],
            "exception Error audio_true_peak_over_ceiling true_peak_dbtp_hundredths observed=20 allowed=<= -100"
        );
        assert_eq!(
            lines[6],
            "exception Warning audio_loudness_out_of_tolerance integrated_lufs_hundredths observed=-1806 allowed=-1500..=-1300"
        );
        assert_eq!(lines.len(), 8, "{text}");
        assert!(!text.contains('"'), "{text}");

        // Evidence only: nothing moved.
        assert_eq!(service.snapshot().unwrap().0, TimelineRevision(0));
    }

    /// AU3 §2.3 / F12 / A15: `get_delivery_profiles` publishes each profile's
    /// loudness target beside its raster and codecs, and its description
    /// says so.
    #[test]
    fn au3_get_delivery_profiles_publishes_each_profiles_loudness_target() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let listed = service
            .call_blocking(CallToolRequestParams::new("get_delivery_profiles"))
            .unwrap();
        assert_eq!(listed.is_error, Some(false), "{listed:?}");
        let profiles = listed.structured_content.as_ref().unwrap()["profiles"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(profiles.len(), 4);
        for profile in &profiles {
            let expected = match profile["id"].as_str().unwrap() {
                "source_master" => -2_300,
                "youtube_1080p" | "vertical_short" | "square_social" => -1_400,
                other => panic!("unexpected profile {other}"),
            };
            let target = &profile["loudness_target"];
            assert_eq!(target["integrated_lufs_hundredths"], expected, "{profile}");
            assert_eq!(target["tolerance_lu_hundredths"], 100, "{profile}");
            assert_eq!(
                target["true_peak_ceiling_dbtp_hundredths"], -100,
                "{profile}"
            );
            assert!(
                target.get("loudness_range_max_lu_hundredths").is_none(),
                "no profile publishes a range maximum: {profile}"
            );
        }
        let tools = KinewrightMcp::tools().unwrap();
        let description = tools
            .iter()
            .find(|tool| tool.name == "get_delivery_profiles")
            .unwrap()
            .description
            .clone()
            .unwrap();
        assert!(
            description.ends_with("bitrates, and the loudness target normalization and QC read."),
            "{description}"
        );
        let levels = tools
            .iter()
            .find(|tool| tool.name == "get_audio_levels")
            .unwrap()
            .description
            .clone()
            .unwrap();
        assert!(levels.contains("which is what a muted or solo-suppressed track reports"));
        assert!(levels.contains("a range shorter than one 400 ms gating block is refused"));
    }

    #[test]
    fn m34_agent_tools_expose_creator_plans_tracking_and_delivery_jobs() {
        let tools = KinewrightMcp::tools().unwrap();
        let names = tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<BTreeSet<_>>();
        for name in [
            "plan_beat_pacing",
            "plan_music_fit",
            "plan_speaker_multicam",
            "track_reframe_subject",
            "get_color_context",
            "render_color_proof",
            "get_delivery_profiles",
            "get_delivery_conformance",
            "queue_export",
            "get_export_jobs",
            "cancel_export",
        ] {
            assert!(names.contains(name), "missing M34 tool {name}");
        }

        let mut registered = crate::schema::capability_tool_names().unwrap();
        registered.sort_unstable();
        let mut served = tools
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect::<Vec<_>>();
        served.sort_unstable();
        assert_eq!(registered, served);

        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let profiles = service.delivery_profiles().unwrap();
        let profiles = profiles.structured_content.unwrap();
        let source_master = profiles["profiles"]
            .as_array()
            .unwrap()
            .iter()
            .find(|profile| profile["id"] == "source_master")
            .unwrap();
        assert_eq!(source_master["delivery_color"]["primaries"], "bt709");
        assert_eq!(source_master["delivery_color"]["matrix"], "bt709");
        assert_eq!(source_master["delivery_color"]["range"], "limited");

        let conformance = service
            .delivery_conformance(&DeliveryConformanceArgs {
                profile: DeliveryProfile::SourceMaster,
                focus_x_percent: 50,
                focus_y_percent: 50,
                delivery_bit_depth: DeliveryEncodeDepth::Eight,
            })
            .unwrap();
        let conformance = conformance.structured_content.unwrap();
        assert_eq!(
            conformance["delivery_color"],
            source_master["delivery_color"]
        );
        assert_eq!(
            conformance["report"]["delivery_color"],
            source_master["delivery_color"]
        );
    }

    #[test]
    fn color_context_is_a_read_only_internal_capability_with_revisioned_source_data() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        assert!(registry.iter().any(|tool| tool.name == "get_color_context"));
        assert!(
            registry
                .iter()
                .any(|tool| tool.name == "plan_primary_correction")
        );
        let served = KinewrightMcp::served_tools().unwrap();
        assert!(served.iter().all(|tool| tool.name != "get_color_context"));

        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let before = service.snapshot().unwrap();
        let result = service
            .call_blocking(CallToolRequestParams::new("get_color_context"))
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let value = result.structured_content.unwrap();
        assert_eq!(value["timeline_revision"], 0);
        assert_eq!(value["color_context"]["working"]["primaries"], "bt709");
        assert_eq!(value["color_context"]["working"]["matrix"], "rgb");
        assert_eq!(
            value["color_context"]["working"]["confidence_basis_points"],
            10_000
        );
        assert_eq!(
            value["color_context"]["working"]["provenance"],
            "application_default"
        );
        assert_eq!(value["color_context"]["monitoring"]["range"], "full");
        assert_eq!(value["color_context"]["delivery"]["range"], "limited");
        assert_eq!(value["assets"].as_array().unwrap().len(), 1);
        assert_eq!(value["assets"][0]["id"], 1);
        assert_eq!(
            value["assets"][0]["source"]["raw_description"]["primaries"],
            "unknown"
        );
        assert_eq!(
            value["assets"][0]["source"]["raw_description"]["confidence_basis_points"],
            0
        );
        assert_eq!(
            value["assets"][0]["source"]["raw_description"]["provenance"],
            "unknown"
        );
        assert_eq!(
            value["assets"][0]["source"]["status"]["status"],
            "needs_color_override"
        );
        assert_eq!(value["assets"][0]["managed_blocking"], true);
        assert_eq!(service.snapshot().unwrap(), before);

        let invoked = service
            .call_blocking(
                CallToolRequestParams::new("invoke_capability").with_arguments(
                    json!({"name": "get_color_context", "arguments": {}})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(invoked.is_error, Some(false));
        assert_eq!(invoked.structured_content.unwrap()["timeline_revision"], 0);
    }

    /// CC3 §8: both planners join the internal registry as read-only planner
    /// capabilities, stay off the seven-tool served surface, and return exact
    /// unapplied operations through the compact dispatcher.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn cc3_planners_are_read_only_internal_planner_capabilities() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let served = KinewrightMcp::served_tools().unwrap();
        let catalog = capabilities(&registry);
        for name in ["plan_color_wheels", "plan_color_curves"] {
            let tool = registry
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("{name} must be an internal capability"));
            assert_eq!(
                tool.annotations
                    .as_ref()
                    .and_then(|annotations| annotations.read_only_hint),
                Some(true),
                "{name} is evidence-only"
            );
            assert!(
                served.iter().all(|tool| tool.name != name),
                "{name} must not enlarge the served surface"
            );
            let capability = catalog
                .iter()
                .find(|capability| capability.name == name)
                .unwrap();
            assert_eq!(capability.kind, CapabilityKind::Planner);
            assert!(is_invocable_capability(name));
        }

        let (seed_core, playback, analysis) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed).clone();
        document.media_pool[0].color_description = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        };
        let core = Core::for_test(document).unwrap();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let before = service.snapshot().unwrap();

        let invoke = |name: &str, arguments: serde_json::Value| {
            service
                .call_blocking(
                    CallToolRequestParams::new("invoke_capability").with_arguments(
                        json!({"name": name, "arguments": arguments})
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                )
                .unwrap()
        };

        let wheels = invoke(
            "plan_color_wheels",
            json!({
                "expected_revision": 0,
                "clip_id": 1,
                "parameters": {"gain_red_thousandths": 1_200}
            }),
        );
        assert_eq!(wheels.is_error, Some(false));
        let wheels = wheels.structured_content.unwrap();
        assert_eq!(wheels["applied"], false);
        assert_eq!(wheels["evidence_only"], true);
        assert_eq!(wheels["kind"], "color_wheels");
        assert_eq!(wheels["created_new_node"], true);
        assert_eq!(wheels["existing_color_node_count"], 0);
        assert_eq!(wheels["resolved_parameters"]["gain_red_thousandths"], 1_200);
        assert_eq!(
            wheels["resolved_parameters"]["gain_blue_thousandths"],
            1_000
        );
        assert_eq!(wheels["operations"].as_array().unwrap().len(), 1);
        assert_eq!(wheels["after"]["color_node_count"], 1);

        let curves = invoke(
            "plan_color_curves",
            json!({
                "expected_revision": 0,
                "clip_id": 1,
                "curves": {"master": [[0, 0], [5_000, 6_000], [10_000, 10_000]]}
            }),
        );
        assert_eq!(curves.is_error, Some(false));
        let curves = curves.structured_content.unwrap();
        assert_eq!(curves["applied"], false);
        assert_eq!(curves["kind"], "color_curves");
        assert_eq!(
            curves["resolved_curves"]["master"],
            json!([[0, 0], [5_000, 6_000], [10_000, 10_000]])
        );
        assert_eq!(curves["requested_parameters"]["master_point_count"], 3);
        assert_eq!(curves["requested_parameters"]["master_y1"], 6_000);

        // A rejected request keeps the CC1/CC2 field/observed/allowed shape.
        let rejected = invoke(
            "plan_color_curves",
            json!({
                "expected_revision": 0,
                "clip_id": 1,
                "curves": {"red": [[0, 0], [5_000, 0], [5_000, 9_000]]}
            }),
        );
        assert_eq!(rejected.is_error, Some(true));
        let rejected = rejected.structured_content.unwrap();
        assert_eq!(rejected["code"], "invalid_curve_points");
        assert_eq!(rejected["details"]["field"], "curves.red[2].x");
        assert_eq!(rejected["details"]["observed"], 5_000);
        assert_eq!(rejected["applied"], false);

        assert_eq!(
            service.snapshot().unwrap(),
            before,
            "neither planner may touch the live document"
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn render_color_proof_returns_mapped_before_after_evidence_without_mutating() {
        let (seed_core, playback, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed).clone();
        document.media_pool[0].color_description = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        };
        document.tracks[0].clips[0].effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(6),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                ParamValue::Integer(100),
            )]),
            keyframes: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                AutomationCurve {
                    keyframes: vec![
                        Keyframe {
                            at: TimeCode::ZERO,
                            value: 100,
                            interpolation: KeyframeInterpolation::Hold,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                        Keyframe {
                            at: TimeCode(12),
                            value: 750,
                            interpolation: KeyframeInterpolation::Hold,
                            tangent_in: 0,
                            tangent_out: 0,
                        },
                    ],
                },
            )]),
        });
        document.tracks[0].clips[0].effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(7),
            name: "look_lut".to_owned(),
            parameters: BTreeMap::new(),
            keyframes: BTreeMap::new(),
        });
        document.tracks[0].clips[0].effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(8),
            name: "cube_lut".to_owned(),
            parameters: BTreeMap::from([(
                "path".to_owned(),
                ParamValue::Text("fixture.cube".to_owned()),
            )]),
            keyframes: BTreeMap::new(),
        });
        document.tracks.push(Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(2),
                asset: AssetId::default(),
                source_range: TimeCode::ZERO..TimeCode(60),
                content: ClipContent::Title(Title {
                    text: "CC1 proof overlay".to_owned(),
                    font_size_token: 2,
                    color_token: 1,
                    position: TitlePosition::Top,
                    background_scrim: false,
                    fade_in_frames: TimeCode(3),
                    fade_out_frames: TimeCode(4),
                    caption_preset: None,
                }),
                timeline_start: TimeCode::ZERO,
                effects: Vec::new(),
                transition_in: None,
                link: None,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
            }],
        });
        document.validate().unwrap();
        let proof_document = document.clone();
        let core = Core::for_test(document).unwrap();
        let before = RgbaImage {
            width: 2,
            height: 2,
            pixels: [32, 32, 32, 255].repeat(4),
        };
        let after = RgbaImage {
            width: 2,
            height: 2,
            pixels: [255, 64, 32, 255].repeat(4),
        };
        let media = Arc::new(NoopMedia {
            thumbnail_frames: BTreeMap::from([(TimeCode(12), before.clone())]),
            candidate_thumbnail_frames: BTreeMap::from([(TimeCode(12), after.clone())]),
            candidate_effect_id: Some(EffectId(6)),
            candidate_primary_exposure_milli_stops: Some(1_000),
            ..NoopMedia::default()
        });
        let service =
            KinewrightMcp::new(core, playback, media.clone(), ConfirmationBroker::default());
        let before_snapshot = service.snapshot().unwrap();
        let result = service
            .call_blocking(
                CallToolRequestParams::new("render_color_proof").with_arguments(
                    json!({
                        "expected_revision": 0,
                        "clip_id": 1,
                        "timecode": 12,
                        "parameters": {"exposure_milli_stops": 1_000},
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        assert_eq!(result.content.len(), 2);
        let value = result.structured_content.unwrap();
        assert_eq!(value["timeline_revision"], 0);
        assert_eq!(value["clip_id"], 1);
        assert_eq!(value["asset_id"], 1);
        assert_eq!(value["project_frame"], 12);
        assert_eq!(value["render_kind"], "test_double");
        assert_eq!(value["renderer"], "analysis.monitor_proof_for_document");
        assert_eq!(value["backend"], "test_double");
        assert_eq!(value["adapter"], "test_double");
        assert_eq!(value["software_fallback"], true);
        assert_eq!(value["gpu_claim"], false);
        assert_eq!(value["full_resolution"], true);
        assert_eq!(
            value["legacy_stage_warnings"][0]["code"],
            "legacy_lut_stage"
        );
        assert_eq!(value["legacy_stage_warnings"][0]["effect_id"], 7);
        assert_eq!(
            value["legacy_stage_warnings"][1]["code"],
            "legacy_lut_stage"
        );
        assert_eq!(value["legacy_stage_warnings"][1]["effect_id"], 8);
        assert_eq!(value["cpu_reference"], false);
        assert_eq!(value["decoded_delivery"], false);
        assert_eq!(value["source_profile"], "rec709_video");
        assert_eq!(value["source"]["provenance"], "stream_metadata");
        let active_layers = value["active_rendered_layers"].as_array().unwrap();
        assert_eq!(active_layers.len(), 2);
        assert_eq!(active_layers[0]["track_id"], 1);
        assert_eq!(active_layers[0]["clip_id"], 1);
        assert_eq!(active_layers[0]["content"], "media");
        assert_eq!(active_layers[0]["asset_id"], 1);
        assert_eq!(active_layers[0]["source"]["provenance"], "stream_metadata");
        let effects = active_layers[0]["effects"].as_array().unwrap();
        assert_eq!(effects.len(), 3);
        assert_eq!(effects[0]["effect_index"], 0);
        assert_eq!(effects[0]["effect_id"], 6);
        assert_eq!(effects[0]["name"], "primary_correction");
        assert_eq!(effects[0]["parameters"]["exposure_milli_stops"], 750);
        assert_eq!(effects[0]["keyframes"], json!({}));
        assert_eq!(
            effects[0]["primary_parameters"]["exposure_milli_stops"],
            750
        );
        assert_eq!(
            effects[0]["primary_parameters"]["contrast_pivot_basis_points"],
            5_000
        );
        assert_eq!(active_layers[0]["color_nodes"].as_array().unwrap().len(), 1);
        assert_eq!(active_layers[0]["color_nodes"][0]["effect_id"], 6);
        assert_eq!(
            active_layers[0]["color_nodes"][0]["parameters"]["exposure_milli_stops"],
            750
        );
        assert_eq!(effects[1]["effect_index"], 1);
        assert_eq!(effects[1]["effect_id"], 7);
        assert_eq!(effects[1]["name"], "look_lut");
        assert_eq!(effects[2]["effect_index"], 2);
        assert_eq!(effects[2]["effect_id"], 8);
        assert_eq!(effects[2]["name"], "cube_lut");
        assert_eq!(
            active_layers[0]["availability"]["kind"],
            "online_unverified"
        );
        assert_eq!(active_layers[1]["track_id"], 2);
        assert_eq!(active_layers[1]["clip_id"], 2);
        assert_eq!(active_layers[1]["content"], "title");
        assert_eq!(active_layers[1]["title"]["text"], "CC1 proof overlay");
        assert_eq!(active_layers[1]["title"]["font_size_token"], 2);
        assert_eq!(active_layers[1]["title"]["color_token"], 1);
        assert_eq!(active_layers[1]["title"]["position"], "top");
        assert!(active_layers[1].get("asset_id").is_none());
        assert!(active_layers[1].get("source").is_none());
        assert!(active_layers[1].get("source_fingerprint").is_none());
        assert!(active_layers[1].get("availability").is_none());
        assert_eq!(
            value["active_rendered_sources"].as_array().unwrap().len(),
            1
        );
        assert_eq!(value["active_rendered_sources"][0]["track_id"], 1);
        assert_eq!(value["active_rendered_sources"][0]["clip_id"], 1);
        assert_eq!(value["active_rendered_sources"][0]["asset_id"], 1);
        assert_eq!(
            value["active_rendered_sources"][0]["source"]["provenance"],
            "stream_metadata"
        );
        assert_eq!(
            value["active_rendered_sources"][0]["availability"]["kind"],
            "online_unverified"
        );
        assert_eq!(
            value["active_rendered_sources"][0]["legacy_stage_warnings"],
            value["legacy_stage_warnings"]
        );
        assert_eq!(value["formats"]["input"]["bit_depth"], 8);
        assert_eq!(value["formats"]["output"]["bit_depth"], "rgba8");
        let resized_pixels = |image: &RgbaImage| {
            image::imageops::resize(
                &image::RgbaImage::from_raw(image.width, image.height, image.pixels.clone())
                    .unwrap(),
                320,
                180,
                image::imageops::FilterType::Nearest,
            )
            .into_raw()
        };
        assert_eq!(
            value["hashes"]["before_rgba8_pixels_sha256"],
            kinewright_media::sha256_bytes(&resized_pixels(&before))
        );
        assert_eq!(
            value["hashes"]["after_rgba8_pixels_sha256"],
            kinewright_media::sha256_bytes(&resized_pixels(&after))
        );
        for label in [
            "before_rgba8_pixels_sha256",
            "after_rgba8_pixels_sha256",
            "before_png_bytes_sha256",
            "after_png_bytes_sha256",
            "contact_sheet_rgba8_pixels_sha256",
            "contact_sheet_png_bytes_sha256",
        ] {
            assert_eq!(
                value["hashes"][label].as_str().unwrap().len(),
                64,
                "{label}"
            );
        }
        assert_eq!(
            value["primary_correction"]["resolved_parameters"]
                .as_object()
                .unwrap()
                .len(),
            10
        );
        let operations = value["operations"].as_array().unwrap();
        assert_eq!(operations.len(), 1);
        assert!(operations[0].get("AddEffect").is_none());
        assert_eq!(operations[0]["SetEffectParam"]["effect"], 6);
        assert_eq!(
            operations[0]["SetEffectParam"]["name"],
            "exposure_milli_stops"
        );
        assert_eq!(operations[0]["SetEffectParam"]["value"], 1_000);
        assert_eq!(
            value["unsupported_layer_warnings"]
                .as_array()
                .unwrap()
                .len(),
            2,
            "the two post-primary LUT stages must be reported: {}",
            value["unsupported_layer_warnings"]
        );
        assert_eq!(
            value["unsupported_layer_warnings"][0]["code"],
            "legacy_lut_stage"
        );
        assert_eq!(value["unsupported_layer_warnings"][0]["blocking"], false);
        assert_eq!(
            value["active_rendered_layers"][0]["source"]["status"]["status"],
            "supported"
        );
        assert_eq!(value["cells"][0]["cell"], "before");
        assert_eq!(value["cells"][1]["cell"], "after");
        assert_eq!(value["objective"]["max_channel_delta_code_values"], 223);
        assert_eq!(
            value["objective"]["mean_channel_delta_milli_code_values"],
            85_000
        );
        assert!(
            value["objective"]["clipping_basis_points"]["after"]
                .as_u64()
                .unwrap()
                > 0
        );
        assert_eq!(value["evidence_only"], true);
        assert_eq!(value["applied"], false);
        assert_eq!(service.snapshot().unwrap(), before_snapshot);

        let mut freeze_document = proof_document.clone();
        freeze_document.tracks[1].clips[0].asset = AssetId(1);
        freeze_document.tracks[1].clips[0].content =
            ClipContent::Freeze(kinewright_core::FreezeFrame {
                source_frame: TimeCode(3),
            });
        freeze_document.validate().unwrap();
        let freeze_service = KinewrightMcp::new(
            Core::for_test(freeze_document).unwrap(),
            Arc::new(NoopMedia::default()),
            Arc::new(NoopMedia {
                thumbnail_frames: BTreeMap::from([(TimeCode(12), before.clone())]),
                candidate_thumbnail_frames: BTreeMap::from([(TimeCode(12), after.clone())]),
                candidate_effect_id: Some(EffectId(9)),
                ..NoopMedia::default()
            }),
            ConfirmationBroker::default(),
        );
        let freeze_result = freeze_service
            .render_color_proof(&RenderColorProofArgs {
                effect_id: None,
                look_comparison: None,
                matte_comparison: None,
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(12),
                profile_assumption: None,
                parameters: BTreeMap::new(),
            })
            .unwrap();
        assert_eq!(freeze_result.is_error, Some(false));
        let freeze_manifest = freeze_result.structured_content.unwrap();
        let freeze_layers = freeze_manifest["active_rendered_layers"]
            .as_array()
            .unwrap();
        assert_eq!(freeze_layers[1]["content"], "freeze");
        assert_eq!(freeze_layers[1]["source_frame"], 3);
        assert!(freeze_layers[1]["effects"].is_array());

        let stale = service
            .call_blocking(
                CallToolRequestParams::new("render_color_proof").with_arguments(
                    json!({
                        "expected_revision": 1,
                        "clip_id": 1,
                        "timecode": 12,
                        "parameters": {},
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(stale.is_error, Some(true));
        assert_eq!(
            stale.structured_content.unwrap()["code"],
            "revision_conflict"
        );

        for (kind, code) in [
            (MediaAvailabilityKind::OfflineMissing, "media_offline"),
            (MediaAvailabilityKind::Changed, "media_changed"),
        ] {
            let media = Arc::new(NoopMedia {
                availability_by_asset: BTreeMap::from([(
                    AssetId(1),
                    MediaAvailabilityStatus {
                        kind,
                        observed_fingerprint: None,
                        reason: Some("test proof availability".to_owned()),
                    },
                )]),
                ..NoopMedia::default()
            });
            let unavailable = KinewrightMcp::new(
                Core::for_test(proof_document.clone()).unwrap(),
                Arc::new(NoopMedia::default()),
                media,
                ConfirmationBroker::default(),
            );
            let result = unavailable
                .render_color_proof(&RenderColorProofArgs {
                    effect_id: None,
                    look_comparison: None,
                    matte_comparison: None,
                    expected_revision: TimelineRevision(0),
                    clip_id: ClipId(1),
                    timecode: TimeCode(12),
                    profile_assumption: None,
                    parameters: BTreeMap::new(),
                })
                .unwrap();
            assert_eq!(result.is_error, Some(true));
            assert_eq!(result.structured_content.unwrap()["code"], code);
        }

        let mut incompatible_document = proof_document.clone();
        incompatible_document.color_context.working.transfer = ColorTransfer::Bt709;
        let incompatible = KinewrightMcp::new(
            Core::for_test(incompatible_document).unwrap(),
            Arc::new(NoopMedia::default()),
            Arc::new(NoopMedia::default()),
            ConfirmationBroker::default(),
        );
        let result = incompatible
            .render_color_proof(&RenderColorProofArgs {
                effect_id: None,
                look_comparison: None,
                matte_comparison: None,
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(12),
                profile_assumption: None,
                parameters: BTreeMap::new(),
            })
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(
            result.structured_content.unwrap()["code"],
            "unsupported_color_pipeline"
        );

        let failed_media = Arc::new(NoopMedia {
            render_error: Some("test compositor failure".to_owned()),
            ..NoopMedia::default()
        });
        let failed = KinewrightMcp::new(
            Core::for_test(proof_document.clone()).unwrap(),
            Arc::new(NoopMedia::default()),
            failed_media,
            ConfirmationBroker::default(),
        );
        let result = failed
            .render_color_proof(&RenderColorProofArgs {
                effect_id: None,
                look_comparison: None,
                matte_comparison: None,
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(12),
                profile_assumption: None,
                parameters: BTreeMap::new(),
            })
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert_eq!(
            result.structured_content.unwrap()["code"],
            "color_proof_render_failed"
        );

        let unsupported_media = Arc::new(NoopMedia {
            proof_error: Some(MediaError::UnsupportedDecoderFormat {
                path: PathBuf::from("fixture.mp4").into_boxed_path(),
                format: "yuv444p10le".to_owned(),
                declared_bit_depth: Some(8),
                decoder_bit_depth: Some(10),
                reason: "managed source depth mismatch".to_owned(),
            }),
            ..NoopMedia::default()
        });
        let unsupported = KinewrightMcp::new(
            Core::for_test(proof_document).unwrap(),
            Arc::new(NoopMedia::default()),
            unsupported_media,
            ConfirmationBroker::default(),
        );
        let result = unsupported
            .render_color_proof(&RenderColorProofArgs {
                effect_id: None,
                look_comparison: None,
                matte_comparison: None,
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(12),
                profile_assumption: None,
                parameters: BTreeMap::new(),
            })
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "unsupported_decoder_format");
        assert_eq!(structured["details"]["format"], "yuv444p10le");
        assert_eq!(structured["details"]["decoder_bit_depth"], 10);
    }

    fn probed_color_description() -> ColorDescription {
        ColorDescription {
            primaries: ColorPrimaries::Bt2020,
            transfer: ColorTransfer::AribStdB67,
            matrix: ColorMatrix::Bt2020Ncl,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Ten,
            confidence_basis_points: 8_765,
            provenance: ColorProvenance::StreamMetadata,
        }
    }

    fn user_color_override() -> ColorDescription {
        ColorDescription {
            primaries: ColorPrimaries::DisplayP3,
            transfer: ColorTransfer::Gamma22,
            matrix: ColorMatrix::Rgb,
            range: ColorRange::Full,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Twelve,
            confidence_basis_points: 9_321,
            provenance: ColorProvenance::UserOverride,
        }
    }

    fn color_override_request(
        expected_revision: u64,
        description: &ColorDescription,
    ) -> CallToolRequestParams {
        CallToolRequestParams::new("set_asset_color_description").with_arguments(
            json!({
                "expected_revision": expected_revision,
                "asset": 1,
                "color_description": description,
            })
            .as_object()
            .unwrap()
            .clone(),
        )
    }

    fn source_color(service: &KinewrightMcp) -> serde_json::Value {
        service
            .source_info(&SourceInfoArgs {
                asset_id: AssetId(1),
                source_in: None,
                source_out: None,
            })
            .unwrap()
            .structured_content
            .unwrap()["asset"]["color_description"]
            .clone()
    }

    fn assert_wire_color(value: &serde_json::Value, confidence: u16, provenance: &str) {
        assert_eq!(value["confidence_basis_points"], confidence);
        assert_eq!(value["provenance"], provenance);
    }

    /// The CC3 §10.3 item 12 stack: a managed primary, a *bypassed but
    /// non-neutral* wheels node, and a three-point curves node, in that
    /// serialized order.
    fn ordered_colour_node_document() -> Document {
        let (seed_core, _, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed).clone();
        document.media_pool[0].color_description = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        };
        let effects = &mut document.tracks[0].clips[0].effects;
        effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(6),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                ParamValue::Integer(250),
            )]),
            keyframes: BTreeMap::new(),
        });
        effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(7),
            name: "color_wheels".to_owned(),
            parameters: BTreeMap::from([
                (
                    "gain_red_thousandths".to_owned(),
                    ParamValue::Integer(1_400),
                ),
                ("bypass".to_owned(), ParamValue::Integer(1)),
            ]),
            keyframes: BTreeMap::new(),
        });
        effects.push(Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(8),
            name: "color_curves".to_owned(),
            parameters: BTreeMap::from([
                ("master_point_count".to_owned(), ParamValue::Integer(3)),
                ("master_x1".to_owned(), ParamValue::Integer(5_000)),
                ("master_y1".to_owned(), ParamValue::Integer(6_000)),
            ]),
            keyframes: BTreeMap::new(),
        });
        document.validate().unwrap();
        document
    }

    /// CC3 §10.3 item 12, ordered-stage half: the proof manifest's colour-node
    /// stack is `clip.effects` order, which is the compositor's evaluation
    /// order. `kinewright-media` exposes no stage manifest, so the agent's
    /// `render_color_proof` surface is where the ordering is observable.
    #[test]
    fn render_color_proof_reports_the_ordered_colour_node_stack_in_clip_effect_order() {
        let (_, playback, _) = fixture();
        let document = ordered_colour_node_document();
        let frame = RgbaImage {
            width: 2,
            height: 2,
            pixels: [32, 32, 32, 255].repeat(4),
        };
        let media = Arc::new(NoopMedia {
            thumbnail_frames: BTreeMap::from([(TimeCode(12), frame.clone())]),
            candidate_thumbnail_frames: BTreeMap::from([(TimeCode(12), frame)]),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(
            Core::for_test(document).unwrap(),
            playback,
            media,
            ConfirmationBroker::default(),
        );
        let result = service
            .render_color_proof(&RenderColorProofArgs {
                effect_id: None,
                look_comparison: None,
                matte_comparison: None,
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(12),
                profile_assumption: None,
                parameters: BTreeMap::new(),
            })
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let value = result.structured_content.unwrap();
        let nodes = value["active_rendered_layers"][0]["color_nodes"]
            .as_array()
            .expect("the proof manifest carries an ordered colour-node stack")
            .clone();
        assert_eq!(nodes.len(), 3);
        assert_eq!(
            nodes
                .iter()
                .map(|node| (
                    node["stage_index"].as_u64(),
                    node["kind"].as_str(),
                    node["effect_id"].as_u64()
                ))
                .collect::<Vec<_>>(),
            vec![
                (Some(0), Some("primary_correction"), Some(6)),
                (Some(1), Some("color_wheels"), Some(7)),
                (Some(2), Some("color_curves"), Some(8)),
            ],
            "the manifest order must equal clip.effects order",
        );

        assert_eq!(nodes[1]["bypass"], 1);
        assert_eq!(nodes[1]["active"], false);
        assert_eq!(nodes[1]["inactive_reason"], "bypassed");
        assert_eq!(
            nodes[1]["parameters"]["gain_red_thousandths"], 1_400,
            "a bypassed node keeps every stored value",
        );

        assert_eq!(nodes[2]["active"], true);
        assert_eq!(
            nodes[2]["curves"]["master"]["points"],
            json!([[0, 0], [5_000, 6_000], [10_000, 10_000]]),
            "the omitted third point resolves to its (10000, 10000) neutral",
        );
        assert_eq!(nodes[2]["curves"]["master"]["truncated"], false);
        assert_eq!(nodes[2]["curves"]["red"]["structural_identity"], true);
    }

    /// MO2 R8/R25: the four generated mutators drive the real dispatcher —
    /// revision-gated, typed refusals surfaced as tool errors, and the
    /// timeline read-back naming what they wrote.
    #[test]
    fn mo2_generated_mutators_create_blend_and_recolour() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let call = |name: &str, arguments: serde_json::Value| {
            service
                .call_blocking(
                    CallToolRequestParams::new(name.to_owned())
                        .with_arguments(arguments.as_object().unwrap().clone()),
                )
                .unwrap()
        };
        let text = |result: &CallToolResult| result.content[0].as_text().unwrap().text.clone();

        let solid = call(
            "add_solid_clip",
            json!({"expected_revision": 0, "track": 1, "timeline_start": 60,
                   "duration": 30, "color": {"r": 255, "g": 16, "b": 0}}),
        );
        assert_eq!(solid.is_error, Some(false), "{}", text(&solid));
        let refused = call(
            "add_adjustment_clip",
            json!({"expected_revision": 1, "track": 1, "timeline_start": 90,
                   "duration": 30, "effects": [{"id": 1, "name": "chroma_key",
                   "parameters": {}, "keyframes": {}}]}),
        );
        assert_eq!(refused.is_error, Some(true));
        assert!(
            text(&refused).contains("adjustment clip 3 cannot carry effect \"chroma_key\""),
            "{}",
            text(&refused)
        );
        let adjustment = call(
            "add_adjustment_clip",
            json!({"expected_revision": 1, "track": 1, "timeline_start": 90,
                   "duration": 30, "effects": []}),
        );
        assert_eq!(adjustment.is_error, Some(false), "{}", text(&adjustment));
        let blend = call(
            "set_clip_blend_mode",
            json!({"expected_revision": 2, "clip": 3, "blend_mode": "screen"}),
        );
        assert_eq!(blend.is_error, Some(false), "{}", text(&blend));
        let recolour = call(
            "set_solid_color",
            json!({"expected_revision": 3, "clip": 1, "color": {"r": 0, "g": 0, "b": 0}}),
        );
        assert_eq!(recolour.is_error, Some(true));
        assert!(text(&recolour).contains("SetSolidColor accepts solid clips only"));
        let stale = call(
            "set_solid_color",
            json!({"expected_revision": 2, "clip": 2, "color": {"r": 0, "g": 0, "b": 0}}),
        );
        assert!(
            text(&stale).contains("revision conflict"),
            "{}",
            text(&stale)
        );

        let (revision, document) = service.snapshot().unwrap();
        assert_eq!(revision, TimelineRevision(3));
        let rendered = crate::render_timeline_state(&document);
        assert!(
            rendered.contains("clip 2 solid=#ff1000 timeline=60f"),
            "{rendered}"
        );
        assert!(
            rendered.contains("clip 3 adjustment timeline=90f")
                && rendered.contains("blend=screen"),
            "{rendered}"
        );
    }

    #[test]
    fn generated_color_override_is_revision_gated_and_undo_restores_probed_metadata() {
        let (seed_core, playback, analysis) = fixture();
        let Event::QueryResult(QueryResult::Document(seed_document)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let probed = probed_color_description();
        let mut document = (*seed_document).clone();
        document.media_pool[0].color_description = probed.clone();
        let core = Core::for_test(document).unwrap();
        let service = KinewrightMcp::new(
            core.clone(),
            playback,
            analysis,
            ConfirmationBroker::default(),
        );

        let override_description = user_color_override();
        let applied = service
            .call_blocking(color_override_request(0, &override_description))
            .unwrap();
        assert_eq!(applied.is_error, Some(false));
        let (revision, applied_document) = service.snapshot().unwrap();
        assert_eq!(revision, TimelineRevision(1));
        assert_eq!(
            applied_document
                .asset(AssetId(1))
                .unwrap()
                .color_description,
            override_description
        );

        assert_wire_color(&source_color(&service), 9_321, "user_override");
        let context = service
            .color_context(&ColorContextArgs::default())
            .unwrap()
            .structured_content
            .unwrap();
        assert_wire_color(
            &context["assets"][0]["source"]["raw_description"],
            9_321,
            "user_override",
        );

        let mut stale_description = override_description.clone();
        stale_description.confidence_basis_points = 9_999;
        let stale = service
            .call_blocking(color_override_request(0, &stale_description))
            .unwrap();
        assert_eq!(stale.is_error, Some(true));
        assert!(
            stale.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("revision conflict")
        );
        assert_eq!(service.snapshot().unwrap().0, TimelineRevision(1));

        let Event::DocumentChanged {
            doc,
            revision: TimelineRevision(2),
            ..
        } = core.request(Command::Undo).unwrap()
        else {
            panic!("undo should restore the probed colour description");
        };
        assert_eq!(doc.asset(AssetId(1)).unwrap().color_description, probed);
        assert_wire_color(&source_color(&service), 8_765, "stream_metadata");
    }

    #[test]
    fn source_path_guard_resolves_a_nonexistent_destination_through_dot_dot() {
        let directory =
            std::env::temp_dir().join(format!("kinewright-source-guard-{}", std::process::id()));
        let nested = directory.join("nested");
        std::fs::create_dir_all(&nested).unwrap();
        let source = directory.join("source.mp4");
        std::fs::write(&source, b"source").unwrap();
        let aliased = nested.join("..").join("source.mp4");

        assert!(paths_resolve_equal(&aliased, &source));

        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn m32_tools_expose_professional_edits_source_monitor_and_faceted_search() {
        let names = KinewrightMcp::tools()
            .unwrap()
            .into_iter()
            .map(|tool| tool.name.into_owned())
            .collect::<Vec<_>>();
        for name in [
            "three_point_edit",
            "patched_three_point_edit",
            "slip_clip",
            "roll_edit",
            "slide_clip",
            "replace_clip",
            "fit_to_fill",
            "get_source_info",
            "plan_source_program_edit",
            "search_media",
        ] {
            assert!(names.iter().any(|candidate| candidate == name));
        }

        let (core, playback, _) = fixture();
        let transcript = Arc::new(AssetTranscript {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: Rational::new(30, 1).unwrap(),
            words: vec![TranscriptWord {
                text: "wedding vows".to_owned(),
                source_start: TimeCode(12),
                source_end: TimeCode(24),
                speaker: Some("Partner".to_owned()),
            }],
        });
        let analysis: Arc<dyn Analysis> = Arc::new(NoopMedia {
            transcript: Some(transcript),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());

        let source = service
            .source_info(&SourceInfoArgs {
                asset_id: AssetId(1),
                source_in: Some(TimeCode(10)),
                source_out: Some(TimeCode(30)),
            })
            .unwrap();
        assert_eq!(source.is_error, Some(false));
        let source = source.structured_content.unwrap();
        assert_eq!(source["timeline_revision"], 0);
        assert_eq!(source["destinations"]["video"][0]["track_id"], 1);
        assert!(
            source["destinations"]["audio"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(source["source_monitor"]["duration"], 20);
        assert_eq!(source["asset"]["color_description"]["primaries"], "unknown");
        assert_eq!(
            source["asset"]["color_description"]["confidence_basis_points"],
            0
        );
        assert_eq!(
            source["asset"]["color_description"]["provenance"],
            "unknown"
        );
        assert_eq!(source["words"][0]["speaker"], "Partner");

        let search = service
            .search_media(&MediaSearchArgs {
                query: Some("vows".to_owned()),
                speaker: Some("partner".to_owned()),
                kind: Some(MediaKind::Video),
                min_width: Some(320),
                min_height: Some(180),
                min_duration_frames: Some(TimeCode(60)),
                min_scene_count: None,
                min_beat_count: None,
                has_transcript: Some(true),
                limit: Some(10),
            })
            .unwrap();
        assert_eq!(search.is_error, Some(false));
        let search = search.structured_content.unwrap();
        assert_eq!(search["total_matches"], 1);
        assert_eq!(search["hits"][0]["word_matches"][0]["source_start"], 12);
    }

    #[test]
    fn source_program_planner_honors_an_explicit_second_video_track_and_commits_revision_safely() {
        let service = source_program_service_with_second_video_track();
        let result = service
            .source_program_edit_plan(&SourceProgramEditArgs {
                expected_revision: TimelineRevision(0),
                asset: AssetId(1),
                source_in: Some(TimeCode(20)),
                source_out: Some(TimeCode(40)),
                timeline_in: Some(TimeCode(10)),
                timeline_out: None,
                mode: ThreePointMode::Overwrite,
                video_track: Some(TrackId(9)),
                audio_track: None,
            })
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["timeline_revision"], 0);
        assert_eq!(structured["destinations"]["video"]["track_id"], 9);
        assert_eq!(structured["source_range"], json!({"start": 20, "end": 40}));
        assert_eq!(
            structured["timeline_range"],
            json!({"start": 10, "end": 30})
        );
        assert_eq!(structured["linked"], false);
        let plan_id = structured["prepared_edit_plan"]["plan_id"]
            .as_u64()
            .expect("prepared plan id");
        assert_eq!(
            service
                .snapshot()
                .unwrap()
                .1
                .tracks
                .iter()
                .find(|track| track.id == TrackId(9))
                .unwrap()
                .clips[0]
                .id,
            ClipId(99)
        );

        let committed = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({
                        "plan_id": plan_id,
                        "expected_revision": 0,
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(committed.is_error, Some(false));
        let (revision, document) = service.snapshot().unwrap();
        assert_eq!(revision, TimelineRevision(1));
        let target = document
            .tracks
            .iter()
            .find(|track| track.id == TrackId(9))
            .unwrap();
        assert_eq!(target.clips.len(), 2);
        let replacement = target
            .clips
            .iter()
            .find(|clip| clip.timeline_start == TimeCode(10))
            .expect("overwrite replacement");
        assert_eq!(replacement.source_range, TimeCode(20)..TimeCode(40));
        assert_eq!(replacement.id, ClipId(99));
        assert!(target.clips.iter().any(|clip| clip.id == ClipId(98)));
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn source_program_planner_prepares_dual_linked_ranges_and_rejects_bad_routes_before_storage() {
        let service = source_program_av_service();
        let empty = service
            .source_program_edit_plan(&SourceProgramEditArgs {
                expected_revision: TimelineRevision(0),
                asset: AssetId(1),
                source_in: Some(TimeCode(0)),
                source_out: Some(TimeCode(10)),
                timeline_in: Some(TimeCode(20)),
                timeline_out: None,
                mode: ThreePointMode::Insert,
                video_track: None,
                audio_track: None,
            })
            .unwrap();
        assert_eq!(empty.is_error, Some(true));
        assert_eq!(
            empty.structured_content.unwrap()["code"],
            "empty_source_patch"
        );

        let wrong_kind = service
            .source_program_edit_plan(&SourceProgramEditArgs {
                expected_revision: TimelineRevision(0),
                asset: AssetId(1),
                source_in: Some(TimeCode(0)),
                source_out: Some(TimeCode(10)),
                timeline_in: Some(TimeCode(20)),
                timeline_out: None,
                mode: ThreePointMode::Insert,
                video_track: Some(TrackId(2)),
                audio_track: None,
            })
            .unwrap();
        assert_eq!(wrong_kind.is_error, Some(true));
        assert_eq!(
            wrong_kind.structured_content.unwrap()["code"],
            "invalid_source_patch_route_kind"
        );

        let stale = service
            .source_program_edit_plan(&SourceProgramEditArgs {
                expected_revision: TimelineRevision(1),
                asset: AssetId(1),
                source_in: Some(TimeCode(0)),
                source_out: Some(TimeCode(10)),
                timeline_in: Some(TimeCode(20)),
                timeline_out: None,
                mode: ThreePointMode::Insert,
                video_track: Some(TrackId(1)),
                audio_track: Some(TrackId(2)),
            })
            .unwrap();
        assert_eq!(stale.is_error, Some(true));
        assert!(
            stale.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("revision conflict")
        );

        let planned = service
            .source_program_edit_plan(&SourceProgramEditArgs {
                expected_revision: TimelineRevision(0),
                asset: AssetId(1),
                source_in: Some(TimeCode(0)),
                source_out: Some(TimeCode(10)),
                timeline_in: Some(TimeCode(20)),
                timeline_out: None,
                mode: ThreePointMode::Insert,
                video_track: Some(TrackId(1)),
                audio_track: Some(TrackId(2)),
            })
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let structured = planned.structured_content.unwrap();
        assert_eq!(structured["timeline_revision"], 0);
        assert_eq!(structured["source_range"], json!({"start": 0, "end": 10}));
        assert_eq!(
            structured["timeline_range"],
            json!({"start": 20, "end": 30})
        );
        assert_eq!(structured["destinations"]["video"]["track_id"], 1);
        assert_eq!(structured["destinations"]["audio"]["track_id"], 2);
        assert_eq!(structured["linked"], true);
        assert_eq!(
            structured["destinations"]["video"]["link_id"],
            structured["destinations"]["audio"]["link_id"]
        );
        assert_eq!(structured["prepared_edit_plan"]["expected_revision"], 0);
        let plan_id = structured["prepared_edit_plan"]["plan_id"]
            .as_u64()
            .expect("prepared plan id");

        let committed = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({
                        "plan_id": plan_id,
                        "expected_revision": 0,
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(committed.is_error, Some(false));
        let (revision, document) = service.snapshot().unwrap();
        assert_eq!(revision, TimelineRevision(1));
        let routed = document
            .tracks
            .iter()
            .flat_map(|track| track.clips.iter())
            .filter(|clip| {
                clip.asset == AssetId(1) && clip.source_range == (TimeCode(0)..TimeCode(10))
            })
            .collect::<Vec<_>>();
        assert_eq!(routed.len(), 2);
        assert_eq!(routed[0].timeline_start, TimeCode(20));
        assert_eq!(routed[1].timeline_start, TimeCode(20));
        assert_eq!(routed[0].link, routed[1].link);

        let source = service
            .source_info(&SourceInfoArgs {
                asset_id: AssetId(1),
                source_in: None,
                source_out: None,
            })
            .unwrap();
        assert_eq!(source.structured_content.unwrap()["timeline_revision"], 1);
    }

    fn raw_patched_operation() -> serde_json::Value {
        json!({
            "op": "patched_three_point_edit",
            "asset": 1,
            "source_in": 0,
            "source_out": 10,
            "timeline_in": 20,
            "timeline_out": null,
            "mode": "insert",
            "video_track": 1,
            "audio_track": null,
        })
    }

    fn mutable_source_service() -> (
        KinewrightMcp,
        Arc<Mutex<BTreeMap<AssetId, MediaAvailabilityStatus>>>,
    ) {
        let (core, playback, _) = fixture();
        let statuses = Arc::new(Mutex::new(BTreeMap::from([(
            AssetId(1),
            MediaAvailabilityStatus {
                kind: MediaAvailabilityKind::OnlineVerified,
                observed_fingerprint: None,
                reason: Some("verified source fixture".to_owned()),
            },
        )])));
        let analysis = Arc::new(NoopMedia {
            availability_override: Some(Arc::clone(&statuses)),
            ..NoopMedia::default()
        });
        (
            KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default()),
            statuses,
        )
    }

    #[test]
    fn raw_prepare_rejects_patched_source_without_verified_media() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let (before_revision, before_document) = service.snapshot().unwrap();
        let result = service
            .call_blocking(
                CallToolRequestParams::new("prepare_edit_plan").with_arguments(
                    json!({
                        "expected_revision": before_revision,
                        "operations": [raw_patched_operation()],
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("online_verified")
        );
        let (after_revision, after_document) = service.snapshot().unwrap();
        assert_eq!(after_revision, before_revision);
        assert_eq!(after_document, before_document);
    }

    #[test]
    fn prepared_patched_source_rechecks_media_at_commit_without_mutation() {
        let (service, statuses) = mutable_source_service();
        let (before_revision, before_document) = service.snapshot().unwrap();
        let prepared = service
            .call_blocking(
                CallToolRequestParams::new("prepare_edit_plan").with_arguments(
                    json!({
                        "expected_revision": before_revision,
                        "operations": [raw_patched_operation()],
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(prepared.is_error, Some(false));
        let plan_id = prepared.structured_content.unwrap()["plan_id"]
            .as_u64()
            .expect("prepared patch plan id");

        statuses.lock().unwrap().insert(
            AssetId(1),
            MediaAvailabilityStatus {
                kind: MediaAvailabilityKind::Changed,
                observed_fingerprint: None,
                reason: Some("source changed after planning".to_owned()),
            },
        );
        let committed = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({
                        "plan_id": plan_id,
                        "expected_revision": before_revision,
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(committed.is_error, Some(true));
        assert!(
            committed.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("online_verified")
        );
        let (after_revision, after_document) = service.snapshot().unwrap();
        assert_eq!(after_revision, before_revision);
        assert_eq!(after_document, before_document);
        assert!(
            service
                .prepared_plans
                .lock()
                .unwrap()
                .get(PreparedPlanId(plan_id))
                .is_some(),
            "failed commit should leave the opaque plan available for reinspection"
        );
    }

    #[test]
    fn verified_patched_source_prepares_and_commits_atomically() {
        let (service, _statuses) = mutable_source_service();
        let prepared = service
            .call_blocking(
                CallToolRequestParams::new("prepare_edit_plan").with_arguments(
                    json!({
                        "expected_revision": 0,
                        "operations": [raw_patched_operation()],
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(prepared.is_error, Some(false));
        let plan_id = prepared.structured_content.unwrap()["plan_id"]
            .as_u64()
            .expect("prepared patch plan id");
        let committed = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({
                        "plan_id": plan_id,
                        "expected_revision": 0,
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(committed.is_error, Some(false));
        let (revision, document) = service.snapshot().unwrap();
        assert_eq!(revision, TimelineRevision(1));
        assert!(document.tracks[0].clips.iter().any(|clip| {
            clip.asset == AssetId(1)
                && clip.source_range == (TimeCode(0)..TimeCode(10))
                && clip.timeline_start == TimeCode(20)
        }));
    }

    fn delete_request() -> CallToolRequestParams {
        CallToolRequestParams::new("delete_clip").with_arguments(
            json!({"expected_revision": 0, "clip": 1})
                .as_object()
                .unwrap()
                .clone(),
        )
    }

    fn plan_request(operations: serde_json::Value) -> CallToolRequestParams {
        CallToolRequestParams::new("apply_edit_plan").with_arguments(serde_json::Map::from_iter([
            ("expected_revision".to_owned(), json!(0)),
            ("operations".to_owned(), operations),
        ]))
    }

    fn wait_for_request(broker: &ConfirmationBroker) -> ConfirmationRequest {
        let deadline = Instant::now() + Duration::from_secs(1);
        loop {
            if let Some(request) = broker.pending_requests().into_iter().next() {
                return request;
            }
            assert!(
                Instant::now() < deadline,
                "confirmation request was not published"
            );
            thread::sleep(Duration::from_millis(2));
        }
    }

    fn invoke_in_background(
        service: KinewrightMcp,
        request: CallToolRequestParams,
    ) -> crossbeam_channel::Receiver<Result<CallToolResult, McpError>> {
        let (sender, receiver) = crossbeam_channel::bounded(1);
        thread::spawn(move || {
            let _ = sender.send(service.call_blocking(request));
        });
        receiver
    }

    #[test]
    fn approved_confirmation_applies_the_operation() {
        let (core, playback, analysis) = fixture();
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(1));
        let result = invoke_in_background(
            KinewrightMcp::new(core.clone(), playback, analysis, broker.clone()),
            delete_request(),
        );
        let request = wait_for_request(&broker);
        assert!(broker.approve(request.id));
        let result = result
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected document query result");
        };
        assert!(document.clip(ClipId(1)).is_none());
    }

    #[test]
    fn rejected_confirmation_returns_a_refusal_tool_result() {
        let (core, playback, analysis) = fixture();
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(1));
        let result = invoke_in_background(
            KinewrightMcp::new(core, playback, analysis, broker.clone()),
            delete_request(),
        );
        let request = wait_for_request(&broker);
        assert!(broker.reject(request.id, "rejected by user"));
        let result = result
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("rejected by user")
        );
    }

    #[test]
    fn confirmation_timeout_rejects_the_operation() {
        let (core, playback, analysis) = fixture();
        let broker = ConfirmationBroker::with_timeout(Duration::from_millis(10));
        let service = KinewrightMcp::new(core, playback, analysis, broker);
        let result = service.call_blocking(delete_request()).unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("timed out")
        );
    }

    #[test]
    fn interrupting_a_pending_confirmation_does_not_deadlock() {
        let (core, playback, analysis) = fixture();
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(30));
        let result = invoke_in_background(
            KinewrightMcp::new(core, playback, analysis, broker.clone()),
            delete_request(),
        );
        let _request = wait_for_request(&broker);
        broker.reject_all("session interrupted");
        let result = result
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("session interrupted")
        );
    }

    #[test]
    fn removing_a_nonempty_track_requires_confirmation() {
        let (core, playback, analysis) = fixture();
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(1));
        let request = CallToolRequestParams::new("remove_track").with_arguments(
            json!({"expected_revision": 0, "track": 1})
                .as_object()
                .unwrap()
                .clone(),
        );
        let result = invoke_in_background(
            KinewrightMcp::new(core, playback, analysis, broker.clone()),
            request,
        );
        let request = wait_for_request(&broker);
        assert!(request.description.contains("1 clip(s)"));
        assert!(broker.reject(request.id, "keep the track"));
        let result = result
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(true));
    }

    #[test]
    fn ripple_delete_is_destructive_while_marker_and_title_edits_are_suggestions() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let document = service.document().unwrap();
        assert!(
            KinewrightMcp::confirmation_description(
                &document,
                &Operation::RippleDeleteClip { clip: ClipId(1) },
            )
            .is_some()
        );
        for operation in [
            Operation::AddMarker {
                marker: Marker {
                    id: MarkerId(1),
                    position: TimeCode(5),
                    label: "Review".to_owned(),
                    color_token: 0,
                },
            },
            Operation::MoveMarker {
                marker: MarkerId(1),
                to: TimeCode(10),
            },
            Operation::RemoveMarker {
                marker: MarkerId(1),
            },
            Operation::AddTitle {
                track: TrackId(1),
                at: TimeCode(60),
                duration: TimeCode(30),
                title: Title::default(),
            },
            Operation::SetTitleParam {
                clip: ClipId(1),
                name: "text".to_owned(),
                value: ParamValue::Text("Title".to_owned()),
            },
        ] {
            assert!(KinewrightMcp::confirmation_description(&document, &operation).is_none());
        }
    }

    #[test]
    fn generated_plan_schema_composes_the_operation_schema() {
        let tool = KinewrightMcp::tools()
            .unwrap()
            .into_iter()
            .find(|tool| tool.name == "apply_edit_plan")
            .unwrap();
        let schema = serde_json::to_string(&tool.input_schema).unwrap();
        assert!(schema.contains("AddTrack"));
        assert!(schema.contains("DeleteClip"));
        assert!(schema.contains("operations"));
    }

    /// IN1 §3 rule 5 row 3: `in1_untagged_vp9.webm`'s pinned probed tuple.
    ///
    /// The Matroska/`WebM` muxer always writes a `Colour/Range` element, so the
    /// untagged `WebM` differs from the untagged MP4 in three of eight fields
    /// and produces the **largest** of the four fixture incidents.
    fn in1_untagged_webm_probe() -> ColorDescription {
        ColorDescription {
            primaries: ColorPrimaries::Unknown,
            transfer: ColorTransfer::Unknown,
            matrix: ColorMatrix::Unknown,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::Unknown,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 4_000,
            provenance: ColorProvenance::StreamMetadata,
        }
    }

    /// One observation built the way IN1 §2.3b rule 24 requires: every string
    /// comes from a core accessor and none is formatted here.
    fn in1_observation(error: &ColorSourceError, probed: &ColorDescription) -> IncidentObservation {
        IncidentObservation {
            code: kinewright_core::IncidentCode::SourceColor(
                SourceColorIncident::from_source_error(error),
            ),
            subject: IncidentSubject::Asset(AssetId(1)),
            observed: error.observed(),
            allowed: Some(error.allowed_values().to_owned()),
            evidence: IncidentEvidence::SourceColor {
                probed: probed.clone(),
                assumption: None,
            },
            revision: TimelineRevision(1),
            name: None,
            transient: false,
        }
    }

    /// Every classifier variant, so a ceiling measured over "all twelve codes"
    /// cannot quietly skip one.
    fn in1_every_source_error() -> Vec<ColorSourceError> {
        vec![
            ColorSourceError::UnknownPrimaries,
            ColorSourceError::UnknownTransfer,
            ColorSourceError::UnknownMatrix,
            ColorSourceError::UnknownRange,
            ColorSourceError::UnknownBitDepth,
            ColorSourceError::UnsupportedPrimaries(ColorPrimaries::Bt2020),
            ColorSourceError::UnsupportedTransfer(ColorTransfer::Smpte2084),
            ColorSourceError::UnsupportedMatrix(ColorMatrix::Bt2020Ncl),
            ColorSourceError::UnsupportedWhitePoint(ColorWhitePoint::D50),
            ColorSourceError::UnsupportedBitDepth(ColorBitDepth::Float32),
            ColorSourceError::UnsupportedCombination {
                primaries: ColorPrimaries::Bt709,
                transfer: ColorTransfer::Srgb,
                matrix: ColorMatrix::Bt709,
                range: ColorRange::Limited,
            },
            // The thirteenth: `unknown_source_white_point` is a code after
            // `IN1b` §3.2 rule 16 (erratum `IN1b`-R4).
            ColorSourceError::UnknownWhitePoint,
        ]
    }

    /// N5/G3: `get_incidents`' exact rule-1a/1b tails. A same-length
    /// substitution keeps every byte pin green by design (IN0), so the words
    /// themselves are pinned here, beside the byte test that calls it.
    fn in2b_rule_1_tails(
        published: &str,
        input_schema: &serde_json::Map<String, serde_json::Value>,
    ) {
        assert!(
            published.ends_with(
                "include_resolved to see resolved incidents including ones restored from earlier sessions."
            ),
            "rule-1a tail moved: {published}"
        );
        assert_eq!(
            input_schema["properties"]["include_resolved"]["description"].as_str(),
            Some(
                "Include incidents already resolved, including ones restored from earlier sessions."
            ),
            "rule-1b tail moved"
        );
    }

    /// IN1 §6.1 rules 1–3, §6.3 rule 13, §6.4 rule 20 and §6.7 rule 33: both
    /// capabilities are registry-only, classified without an override, and
    /// cost exactly the bytes probe-2 measured on these schemas.
    #[test]
    fn in1_the_two_capabilities_are_registry_only_and_cost_their_measured_bytes() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let catalog = capabilities(&registry);

        for (name, kind, serialized, input_schema, description, first_sentence_length) in [
            (
                "get_incidents",
                CapabilityKind::Inspector,
                1_217,
                527,
                530,
                236,
            ),
            (
                "resolve_incident",
                CapabilityKind::Action,
                1_339,
                809,
                365,
                149,
            ),
        ] {
            let tool = registry
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("{name} must be registered"));
            let metrics = ToolSurfaceMetrics::measure(std::slice::from_ref(tool));
            assert_eq!(
                (
                    metrics.serialized_bytes,
                    metrics.input_schema_bytes,
                    metrics.description_bytes
                ),
                (serialized, input_schema, description),
                "{name} moved off IN1 §6.7 rule 33's measurement: {metrics:?}"
            );
            let published = tool.description.as_deref().unwrap_or_default();
            assert_eq!(
                crate::runtime::first_sentence(published).chars().count(),
                first_sentence_length,
                "{name}'s first sentence is what search_capabilities publishes"
            );

            // No `CAPABILITY_KIND_OVERRIDES` entry is needed, and a future
            // rename cannot silently reclassify either capability.
            let descriptor = catalog
                .iter()
                .find(|capability| capability.name == name)
                .unwrap_or_else(|| panic!("{name} must be discoverable"));
            assert_eq!(descriptor.kind, kind, "{name}");

            // Registry-only: invocable through the dispatcher, never served.
            assert!(is_invocable_capability(name), "{name}");
            assert!(
                crate::schema::INSPECTOR_TOOL_NAMES.contains(&name),
                "{name}"
            );
            assert!(
                !crate::runtime::COMPACT_TOOL_NAMES.contains(&name),
                "{name} must not join the served surface"
            );

            if name == "get_incidents" {
                in2b_rule_1_tails(published, &tool.input_schema);
            }
        }

        assert_eq!(crate::schema::INSPECTOR_TOOL_NAMES.len(), 90);
        // IN1 §6.1 rule 3: nothing the dispatcher accepted before is now
        // refused, and no generated operation tool became invocable.
        let stranded = crate::schema::INSPECTOR_TOOL_NAMES
            .into_iter()
            .filter(|name| {
                !is_invocable_capability(name) && !crate::runtime::COMPACT_TOOL_NAMES.contains(name)
            })
            .collect::<Vec<_>>();
        assert_eq!(stranded, ["apply_edit_plan"]);
        assert_eq!(
            operation_tools()
                .unwrap()
                .iter()
                .filter(|definition| is_invocable_capability(&definition.tool.name))
                .count(),
            0
        );

        let get_incidents = registry
            .iter()
            .find(|tool| tool.name == "get_incidents")
            .unwrap();
        let annotations = get_incidents.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(true));
        assert_eq!(annotations.open_world_hint, Some(false));

        let resolve_incident = registry
            .iter()
            .find(|tool| tool.name == "resolve_incident")
            .unwrap();
        let annotations = resolve_incident.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(false));
        // IN1 §6.3 rule 13: `SetAssetColorDescription` is not on the broker's
        // destructive list, so `destructive(true)` would advertise a gate that
        // does not exist.
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(false));
    }

    /// MO2 R24/R25: `preview_solo` is registry-only and costs its measured
    /// row — `2 412 / 1 550 / 703`, Part B's whole `(1,0,1)` move — with the
    /// load-bearing clause first inside the 1 KiB description budget and the
    /// five R24 arguments as the whole, closed input schema.
    #[test]
    fn mo2_preview_solo_costs_its_measured_row() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let tool = registry
            .iter()
            .find(|tool| tool.name == "preview_solo")
            .expect("preview_solo must be registered");
        let metrics = ToolSurfaceMetrics::measure(std::slice::from_ref(tool));
        assert_eq!(
            (
                metrics.serialized_bytes,
                metrics.input_schema_bytes,
                metrics.description_bytes
            ),
            (2_412, 1_550, 703),
            "{metrics:?}"
        );
        let description = tool.description.as_deref().unwrap();
        assert!(description.len() <= 1_024);
        assert!(description.starts_with("Render one video-track clip solo as a PNG strip"));

        let schema = serde_json::to_value(tool.input_schema.as_ref()).unwrap();
        let properties = schema["properties"].as_object().unwrap();
        assert_eq!(
            properties
                .keys()
                .map(String::as_str)
                .collect::<BTreeSet<_>>(),
            BTreeSet::from([
                "clip_id",
                "context",
                "expected_revision",
                "full_res",
                "samples"
            ]),
            "{schema}"
        );
        assert_eq!(
            schema["required"],
            serde_json::json!(["expected_revision", "clip_id"])
        );
        assert_eq!(schema["additionalProperties"], serde_json::json!(false));
        assert_eq!(properties["samples"]["default"], serde_json::json!(8));
        assert_eq!(properties["full_res"]["default"], serde_json::json!(false));
        let context = schema.to_string();
        assert!(
            context.contains("\"isolated\"") && context.contains("\"below\""),
            "{schema}"
        );

        let names = crate::schema::INSPECTOR_TOOL_NAMES;
        let motion = names
            .iter()
            .position(|name| *name == "plan_motion")
            .unwrap();
        assert_eq!(names.get(motion + 1), Some(&"preview_solo"));
        assert!(is_invocable_capability("preview_solo"));
        assert!(!crate::runtime::COMPACT_TOOL_NAMES.contains(&"preview_solo"));
        let annotations = tool.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
    }

    /// MO1 R21: `plan_motion` is registry-only and costs its measured row —
    /// `2 297 / 1 337 / 802` — the whole of Part C's sextuple move.
    ///
    /// Registered directly after `plan_clip_fades`, invocable through the
    /// dispatcher, never served. Read-only: a proposal applies nothing.
    #[test]
    fn mo1_plan_motion_costs_its_measured_row() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let tool = registry
            .iter()
            .find(|tool| tool.name == "plan_motion")
            .expect("plan_motion must be registered");
        let metrics = ToolSurfaceMetrics::measure(std::slice::from_ref(tool));
        assert_eq!(
            (
                metrics.serialized_bytes,
                metrics.input_schema_bytes,
                metrics.description_bytes
            ),
            (2_297, 1_337, 802),
            "{metrics:?}"
        );

        let names = crate::schema::INSPECTOR_TOOL_NAMES;
        let fades = names
            .iter()
            .position(|name| *name == "plan_clip_fades")
            .unwrap();
        assert_eq!(
            names.get(fades + 1),
            Some(&"plan_motion"),
            "plan_motion is registered directly after plan_clip_fades"
        );

        // Registry-only: invocable through the dispatcher, never served.
        assert!(is_invocable_capability("plan_motion"));
        assert!(!crate::runtime::COMPACT_TOOL_NAMES.contains(&"plan_motion"));
        let annotations = tool.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(true));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(true));
        assert_eq!(annotations.open_world_hint, Some(false));
        assert_eq!(
            capabilities(&registry)
                .iter()
                .find(|capability| capability.name == "plan_motion")
                .unwrap()
                .kind,
            CapabilityKind::Planner,
            "no CAPABILITY_KIND_OVERRIDES entry is needed"
        );
    }

    /// IN1 §6.2 rule 9, `IN1b` §3.11 rule 43 and IN2 §4.2 rule 11: the two
    /// token-budget assertions that can fail.
    ///
    /// The agent twin of core's
    /// `in2b_the_ceiling_holds_with_names_saturated_and_819_unmoved_on_every_subject_shape`,
    /// grown from `IN1b`'s 536 pairs to IN2's product: the **74** declared
    /// codes times the **eight** subject variants of `IN1b` §3.3 rule 17 as
    /// amended by erratum `IN1b`-A-R13, times **two probes**, times
    /// {no proposal, a proposal at the cap}, times {open, investigating,
    /// resolved with all telemetry, resolved without the two new fields},
    /// times `IN2B` §10 rule 5's {no name, a name at the cap} — **18 944**
    /// shapes.
    ///
    /// **The probe is an axis, and erratum A-R9 is why.** The wire body's
    /// `recoveries` array is the one thing IN2 §7 rule 1 changed about the
    /// record, putting a **second** action on three of the seventy-four rows. A
    /// Rec.709-incompatible probe demotes every predicated row to `Explain`
    /// and builds no operation at all, so a loop with that probe alone
    /// re-pins the ceiling over a population that cannot see the slice's own
    /// change. This loop measures both probes and asserts a positive count of
    /// shapes whose recoveries carried a `RecoveryKind::Operation`, bounding
    /// that sub-population's worst in its own right.
    ///
    /// The fixture pin is unchanged and still `assert_eq!`-exact at 819 B,
    /// because `IN1b` §3.11 rule 41's byte-identity is structural and every
    /// field IN2 adds — `proposal`, `turns`, `resolver` — carries a
    /// `skip_serializing_if`.
    ///
    /// **The pin is the loop, not a remembered number** (IN2 probe-2
    /// disagreement 4): nothing below asserts an intermediate byte figure.
    ///
    /// The code set is read off [`POLICY`] rather than transcribed, so a code
    /// added to the enum without a policy row cannot slip past the loop: `IN1b`
    /// §9 clause 2's core test is what proves the table is exhaustive over the
    /// enum, and this test inherits that proof rather than repeating it.
    #[test]
    // The loop is six nested axes over 18 944 shapes plus the pinned fixture;
    // splitting it would put the measurement and its assertions in different
    // functions, which is exactly what makes a pin easy to weaken by accident.
    #[allow(clippy::too_many_lines)]
    fn in2b_the_ceiling_holds_with_names_saturated_and_819_unmoved() {
        // The named largest fixture incident, built deterministically: the
        // untagged-`WebM` observation fed twice so `count` is 2 without an
        // engine, and read while still `Open` so no `Duration` reaches the wire.
        let probed = in1_untagged_webm_probe();
        let mut log = IncidentLog::with_start(Instant::now(), None);
        let Observed::Opened(id) = log.observe(in1_observation(
            &ColorSourceError::UnknownPrimaries,
            &probed,
        )) else {
            panic!("the first observation must open an incident");
        };
        assert_eq!(
            log.observe(in1_observation(
                &ColorSourceError::UnknownPrimaries,
                &probed
            )),
            Observed::Deduped(id)
        );
        let incident = log.get(id).unwrap();
        assert_eq!(incident.count, 2);
        assert_eq!(incident.state, IncidentState::Open);
        assert_eq!(
            serde_json::to_vec(incident).unwrap().len(),
            IN1_INCIDENT_SERIALIZED_BYTES,
            "the fixture incident moved off its pinned budget"
        );

        let mut worst = 0_usize;
        let mut worst_shape = String::new();
        let mut with_operation_worst = 0_usize;
        let mut with_operation_shape = String::new();
        // N5/G1: the name arm's own pin — a loop whose saturated arm never
        // lands (deleted, `None`, or short) must fail here, not pass on the
        // unnamed shapes alone.
        let mut named_count = 0_usize;
        let mut named_worst = 0_usize;
        let mut unnamed_worst = 0_usize;
        let mut with_operation = 0_usize;
        let mut measured = 0_usize;
        for entry in POLICY {
            for subject in in1b_every_subject_shape() {
                for probe in [in1b_worst_probe(), in2_rec709_compatible_worst_probe()] {
                    let mut log = IncidentLog::with_start(Instant::now(), None);
                    let Observed::Opened(id) =
                        log.observe(in1b_worst_observation(entry.code, subject, &probe))
                    else {
                        panic!("a fresh log must open {}", entry.code.code());
                    };
                    let opened = log.get(id).unwrap().clone();
                    let carries_operation = opened.recoveries.iter().any(|action| {
                        matches!(action.kind, kinewright_core::RecoveryKind::Operation(_))
                    });
                    for proposal in [None, Some(in2_widest_proposal())] {
                        for (shape, state, telemetry) in [
                            ("open", IncidentState::Open, IncidentTelemetry::default()),
                            (
                                "investigating",
                                IncidentState::Investigating,
                                IncidentTelemetry::default(),
                            ),
                            (
                                "resolved+turns+resolver",
                                IncidentState::Resolved(IncidentOutcome::Explained),
                                in2_widest_telemetry(true),
                            ),
                            (
                                "resolved",
                                IncidentState::Resolved(IncidentOutcome::Explained),
                                in2_widest_telemetry(false),
                            ),
                        ] {
                            // IN2B §10 rule 5's name arm: every shape is
                            // measured with the name absent and saturated at
                            // the d15 ceiling, so the loop itself carries the
                            // +82 B and no remembered number does.
                            for name in [
                                None,
                                Some("n".repeat(kinewright_core::SUBJECT_NAME_CEILING_BYTES)),
                            ] {
                                // The widest id and count this session can reach,
                                // so the measurement is not an artefact of a
                                // one-incident log.
                                let mut widest = opened.clone();
                                widest.id = IncidentId(u64::MAX);
                                widest.count = u32::MAX;
                                widest.state = state;
                                widest.telemetry = telemetry.clone();
                                widest.proposal = proposal.clone();
                                widest.subject_name = name.clone();
                                let bytes = serde_json::to_vec(&widest).unwrap().len();
                                measured += 1;
                                // N5/G1: counted by serialised length, not by
                                // arm — a short or missing saturation scores 0.
                                if name.as_ref().is_some_and(|candidate| {
                                    kinewright_core::json_escaped_len(candidate)
                                        == kinewright_core::SUBJECT_NAME_CEILING_BYTES
                                }) {
                                    named_count += 1;
                                    named_worst = named_worst.max(bytes);
                                } else {
                                    unnamed_worst = unnamed_worst.max(bytes);
                                }
                                assert!(
                                    bytes <= IN1_INCIDENT_SERIALIZED_CEILING_BYTES,
                                    "{} on {subject:?} / {shape} serialises to {bytes} B, over the ceiling",
                                    entry.code.code()
                                );
                                let label = format!(
                                    "{} / {subject:?} / {shape} / recoveries={} / proposal={}",
                                    entry.code.code(),
                                    widest.recoveries.len(),
                                    proposal.is_some()
                                );
                                if bytes > worst {
                                    worst = bytes;
                                    worst_shape = label.clone();
                                }
                                if carries_operation {
                                    with_operation += 1;
                                    if bytes > with_operation_worst {
                                        with_operation_worst = bytes;
                                        with_operation_shape = label;
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        println!("IN2_CEILING measured={measured} worst={worst} shape={worst_shape}");
        println!(
            "IN2_CEILING with_operation={with_operation} worst={with_operation_worst} shape={with_operation_shape}"
        );
        assert_eq!(
            measured,
            71 * 8 * 2 * 2 * 4 * 2,
            "IN2 §4.2 rule 11's shapes, with the probe axis erratum A-R9 adds and the IN2B §10 rule 5 name arm"
        );
        // N5/G1: exactly half the shapes carry a name saturated at the
        // ceiling, and the saturated arm is the worst — the arm cannot be
        // `None`, deleted, or short without failing here.
        assert_eq!(
            named_count,
            measured / 2,
            "the name arm must saturate exactly half the shapes"
        );
        assert!(
            named_worst > unnamed_worst,
            "the saturated name must reach the wire: named worst {named_worst} vs unnamed worst {unnamed_worst}"
        );
        assert_eq!(POLICY.len(), 71);
        // Part A's thirteen classifier variants are thirteen of the 74 rows
        // after erratum `IN1b`-R4, and the loop above measured every one of
        // them: the ceiling did not widen by dropping the colour codes it was
        // originally set from.
        assert_eq!(
            POLICY
                .iter()
                .filter(|entry| matches!(entry.code, kinewright_core::IncidentCode::SourceColor(_)))
                .count(),
            in1_every_source_error().len()
        );
        // The one thing IN2 changes about the wire body's `recoveries` array is
        // §7 rule 1's second action, and a loop that never builds an operation
        // cannot see it (erratum A-R9).
        assert!(
            with_operation > 0,
            "the population must include shapes whose recoveries carry an Operation"
        );
        assert!(
            with_operation_worst <= IN1_INCIDENT_SERIALIZED_CEILING_BYTES,
            "the worst shape carrying an Operation ({with_operation_worst}) exceeds the ceiling ({with_operation_shape})"
        );
        assert!(
            worst > IN1_INCIDENT_SERIALIZED_CEILING_BYTES / 2,
            "the ceiling is the smallest power of two above the measured worst of {worst} B ({worst_shape})"
        );
    }

    /// A proposal at [`INVESTIGATOR_MAX_PROPOSAL_OPERATIONS`] with both strings
    /// at the 240 B serialised cap and a saturated `base_revision`.
    ///
    /// The operations are `#[serde(skip)]` and therefore cost nothing on the
    /// wire, which is the whole point of IN2 §4.2 rule 8.
    fn in2_widest_proposal() -> IncidentProposal {
        let filler = "a".repeat(INVESTIGATOR_EXPLANATION_CEILING_BYTES);
        assert_eq!(
            kinewright_core::json_escaped_len(&filler),
            INVESTIGATOR_EXPLANATION_CEILING_BYTES
        );
        IncidentProposal {
            operations: vec![
                Operation::DeleteClip {
                    clip: ClipId(u64::MAX)
                };
                INVESTIGATOR_MAX_PROPOSAL_OPERATIONS
            ],
            operation_count: INVESTIGATOR_MAX_PROPOSAL_OPERATIONS,
            summary: filler.clone(),
            explanation: filler,
            base_revision: TimelineRevision(u64::MAX),
            stale: true,
        }
    }

    /// Every telemetry field filled at its widest. `turns` and `resolver` are
    /// the two IN2 adds; the `false` arm is the pre-IN2 shape, so the loop
    /// measures both columns. The resolver's three strings are the widest
    /// **real** ones: a harness id, a model id and IN2 §3.7 rule 38's longest
    /// stop sentence.
    fn in2_widest_telemetry(with_session: bool) -> IncidentTelemetry {
        IncidentTelemetry {
            resolved_after: Some(Duration::MAX),
            tool_calls: u32::MAX,
            input_tokens: Some(u64::MAX),
            cached_input_tokens: Some(u64::MAX),
            cache_creation_input_tokens: Some(u64::MAX),
            output_tokens: Some(u64::MAX),
            reasoning_output_tokens: Some(u64::MAX),
            cost_usd_millionths: Some(i64::MIN),
            turns: with_session.then_some(u32::MAX),
            resolver: with_session.then(|| kinewright_core::IncidentResolver::Session {
                harness: "claude-code".to_owned(),
                model: Some("claude-opus-4-1-20250805".to_owned()),
                stop: "the session asked for a confirmation".to_owned(),
            }),
        }
    }

    /// The widest **Rec.709-compatible** probe, so the loop measures the rows
    /// whose recoveries carry a `RecoveryKind::Operation` (erratum A-R9).
    ///
    /// This compatible probe includes operation-valued recoveries in the size check.
    fn in2_rec709_compatible_worst_probe() -> ColorDescription {
        ColorDescription {
            primaries: kinewright_core::ColorPrimaries::Unknown,
            transfer: kinewright_core::ColorTransfer::Unknown,
            matrix: kinewright_core::ColorMatrix::Unknown,
            range: kinewright_core::ColorRange::Limited,
            white_point: kinewright_core::ColorWhitePoint::Unknown,
            bit_depth: kinewright_core::ColorBitDepth::Sixteen,
            confidence_basis_points: u16::MAX,
            provenance: ColorProvenance::Inferred,
        }
    }

    /// The **eight** subject shapes of `IN1b` §3.3 rule 17 as amended by
    /// erratum `IN1b`-A-R13, each at its widest.
    ///
    /// `Chain(Bus(u64::MAX))` is the widest of the eight on the wire —
    /// `{"chain":{"bus":18446744073709551615}}`, 3 B more than
    /// `ExportJob`'s bare string and 5 B more than
    /// `{"lut_asset":18446744073709551615}` — and it is the shape [probe-2c]
    /// measured the worst case on, over seven shapes and over eight.
    fn in1b_every_subject_shape() -> [IncidentSubject; 8] {
        [
            IncidentSubject::Asset(AssetId(u64::MAX)),
            IncidentSubject::Clip(ClipId(u64::MAX)),
            IncidentSubject::Track(TrackId(u64::MAX)),
            IncidentSubject::Chain(AudioChain::Bus(AudioBusId(u64::MAX))),
            IncidentSubject::LutAsset(kinewright_core::LutAssetId(u64::MAX)),
            IncidentSubject::ExportJob,
            IncidentSubject::Project,
            IncidentSubject::Agent,
        ]
    }

    /// probe-2b T2's worst-case inputs, rebuilt against the real types.
    ///
    /// The same shape core's
    /// `in1b_every_code_fits_the_measured_ceiling_on_every_subject_shape`
    /// uses, because it measures the same thing: the widest `observed`, the
    /// widest evidence the code's own rule allows (`IN1b` §3.4 rule 24) and the
    /// widest `allowed` the accessors produce.
    fn in1b_worst_observation(
        code: kinewright_core::IncidentCode,
        subject: IncidentSubject,
        probed: &ColorDescription,
    ) -> IncidentObservation {
        IncidentObservation {
            code,
            subject,
            observed: in1b_worst_observed(code),
            // The widest string a core `allowed_values()` accessor actually
            // returns, rather than a round number: `ColorQcError::NodeRemovalRejected`'s
            // literal, 77 B as measured (agent review 2 N-3 reported 76).
            allowed: Some(
                "an effect the document model permits removing from the clip it is attached to"
                    .to_owned(),
            ),
            evidence: in1b_worst_evidence(code, probed),
            revision: TimelineRevision(u64::MAX),
            name: None,
            transient: false,
        }
    }

    /// The longest rendered `OpError` in the workspace: `ColorStageOrderViolation`'s
    /// template with saturated ids.
    fn in1b_worst_op_error() -> kinewright_core::OpError {
        kinewright_core::OpError::ColorStageOrderViolation {
            clip: ClipId(u64::MAX),
            effect: EffectId(u64::MAX),
            kind: "creative_look".to_owned(),
            color_stage_rank: u8::MAX,
            previous_effect: EffectId(u64::MAX),
            previous_kind: "creative_look".to_owned(),
            previous_color_stage_rank: u8::MAX,
        }
    }

    /// The rendering this loop charges a `MediaError`-evidence incident for, and
    /// what it is **not** (agent review 2 S-3).
    ///
    /// It is not the longest `MediaError` rendering in the workspace. Measured:
    /// `matte_coverage_*` 115 B, `matte_proof_not_a_color_node` 131 B, this
    /// `unsupported_decoder_format` template **254 B**,
    /// `ColorQc(NodeRemovalRejected)` **345 B** — which a `Code::ColorQc(_)`
    /// incident really does carry as [`IncidentEvidence::MediaError`] — and
    /// `SourceColorForAsset` **1 263 B**.
    ///
    /// The 1 263 B one is the reason the ceiling holds and the reason to say so
    /// rather than assume it: `IncidentObservation::from_media_error` routes
    /// `SourceColorForAsset` to `IncidentEvidence::SourceColor`, never to
    /// `MediaError` evidence, so it can never be charged twice (once in
    /// `observed`, once in `evidence.message`). Had it been reachable here the
    /// pair would measure about 3 400 B and breach 2 048. Substituting the
    /// reachable 345 B `ColorQc` rendering instead raises review 2's
    /// independent worst from 1 380 B to 1 570 B, still under the ceiling, so
    /// the constant survives the wider input either way; this helper keeps the
    /// `unsupported_decoder_format` template because it is the pair
    /// [probe-2c] and core measure, and the two figures must be comparable.
    fn in1b_worst_media_error() -> MediaError {
        MediaError::UnsupportedDecoderFormat {
            path: PathBuf::from(
                "/home/editor/Projects/Feature 2026/Media/Day 12/A012C003_260915_R1AB.mov",
            )
            .into_boxed_path(),
            format: "yuv422p10le".to_owned(),
            declared_bit_depth: Some(10),
            decoder_bit_depth: Some(10),
            reason: "the decoder's native format is not a supported integer source surface"
                .to_owned(),
        }
    }

    fn in1b_worst_probe() -> ColorDescription {
        ColorDescription {
            primaries: ColorPrimaries::DisplayP3,
            transfer: ColorTransfer::Unknown,
            matrix: ColorMatrix::Unknown,
            range: ColorRange::Unknown,
            white_point: ColorWhitePoint::Unknown,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 4_000,
            provenance: ColorProvenance::Inferred,
        }
    }

    fn in1b_worst_relink_reason() -> String {
        format!(
            "Cannot relink asset {}: source fingerprint mismatch (expected sha256:{}…, candidate sha256:{}…)",
            u64::MAX,
            "0".repeat(16),
            "f".repeat(16)
        )
    }

    const IN1B_WORST_SOURCE_EDIT_REASON: &str =
        "Source verification did not confirm the original online source; no edit was applied";

    /// The widest evidence each code's own rule allows (`IN1b` §3.4 rule 24).
    fn in1b_worst_evidence(
        code: kinewright_core::IncidentCode,
        probed: &ColorDescription,
    ) -> IncidentEvidence {
        use kinewright_core::{IncidentCode as Code, IncidentFamily, RejectionIncident};
        match code {
            Code::SourceColor(_) => IncidentEvidence::SourceColor {
                probed: probed.clone(),
                assumption: Some(kinewright_core::ColorSourceProfileAssumption::D65),
            },
            Code::Media(_)
            | Code::DeliveryColor(_)
            | Code::DeliveryVerification(_)
            | Code::ColorQc(_) => IncidentEvidence::MediaError {
                code: "delivery_verification_frame_count_out_of_range".to_owned(),
                message: in1b_worst_media_error().to_string(),
            },
            Code::Operation(family) => IncidentEvidence::OpError {
                family,
                op_number: Some(usize::MAX),
                message: in1b_worst_op_error().to_string(),
            },
            Code::LutAssetPolicy | Code::Rejection(RejectionIncident::EditPlan) => {
                IncidentEvidence::OpError {
                    family: IncidentFamily::Malformed,
                    op_number: Some(usize::MAX),
                    message: in1b_worst_op_error().to_string(),
                }
            }
            Code::EditRevisionConflict => IncidentEvidence::Revision {
                expected: TimelineRevision(u64::MAX),
                actual: TimelineRevision(u64::MAX),
            },
            Code::Rejection(RejectionIncident::DeliveryVariant) => {
                IncidentEvidence::DeliveryVariant {
                    reason: format!(
                        "edit plan operation {} failed: {}",
                        usize::MAX,
                        in1b_worst_op_error()
                    ),
                }
            }
            Code::Rejection(RejectionIncident::AgentBranch) => IncidentEvidence::Branch {
                reason: format!(
                    "cherry-pick operation index {} is outside the one-based range 1..={}",
                    u64::MAX,
                    u64::MAX
                ),
            },
            Code::Rejection(RejectionIncident::SourceEdit) => IncidentEvidence::SourceEdit {
                reason: IN1B_WORST_SOURCE_EDIT_REASON.to_owned(),
            },
            Code::Rejection(RejectionIncident::Relink) => IncidentEvidence::Relink {
                reason: in1b_worst_relink_reason(),
            },
            Code::Rejection(RejectionIncident::ProjectSave) => IncidentEvidence::ProjectSave {
                reason: "could not write the project file: No space left on device (os error 28)"
                    .to_owned(),
            },
            Code::Rejection(RejectionIncident::CaptionPlan) => IncidentEvidence::CaptionPlan {
                reason: kinewright_core::CaptionPlanError::AuthoredScriptAlignment.to_string(),
            },
            Code::Label(_) => IncidentEvidence::Plain,
        }
    }

    /// The widest `observed` each code can carry.
    fn in1b_worst_observed(code: kinewright_core::IncidentCode) -> String {
        use kinewright_core::{IncidentCode as Code, RejectionIncident};
        match code {
            // Every colour row's `observed` comes from
            // `ColorSourceError::observed()`; the widest is the formatted tuple.
            Code::SourceColor(_) => ColorSourceError::UnsupportedCombination {
                primaries: ColorPrimaries::DisplayP3,
                transfer: ColorTransfer::Smpte2084,
                matrix: ColorMatrix::Ictcp,
                range: ColorRange::Unknown,
            }
            .observed(),
            Code::Media(_)
            | Code::DeliveryColor(_)
            | Code::DeliveryVerification(_)
            | Code::ColorQc(_) => in1b_worst_media_error().to_string(),
            Code::EditRevisionConflict => format!(
                "expected timeline revision {}, current revision is {}",
                u64::MAX,
                u64::MAX
            ),
            Code::Rejection(RejectionIncident::SourceEdit) => {
                IN1B_WORST_SOURCE_EDIT_REASON.to_owned()
            }
            Code::Rejection(RejectionIncident::Relink) => in1b_worst_relink_reason(),
            // A placeholder site carries whatever the application formatted, so
            // it is measured against the same bound as a typed one.
            _ => in1b_worst_op_error().to_string(),
        }
    }

    /// One incident of one code and subject, opened through the real log.
    fn in1b_incident(observation: IncidentObservation) -> Incident {
        let mut log = IncidentLog::with_start(Instant::now(), None);
        let Observed::Opened(id) = log.observe(observation) else {
            panic!("a fresh log must open the incident");
        };
        log.get(id).expect("the incident was just opened").clone()
    }

    /// A one-asset document, so the colour check has something to read.
    fn in1b_asset_document(color_description: ColorDescription, assumed: bool) -> Document {
        Document {
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: PathBuf::from("fixture.webm"),
                name: "fixture".to_owned(),
                duration: TimeCode(60),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::Video,
                resolution: Some((320, 180)),
                source_fingerprint: MediaSourceFingerprint::default(),
                color_description,
                assumed_from: assumed.then(in1_untagged_webm_probe),
            }],
            ..Document::default()
        }
    }

    /// `IN1b` §6.1 rule 3 and §9 clause 13, the half that still verifies: a
    /// source-colour claim is checked against the document, exactly as Part A
    /// checked it.
    ///
    /// The code match of §6.1 rule 2 must not widen the "nothing to verify"
    /// arm far enough to swallow the one code that does have something to
    /// verify.
    ///
    /// **This test is a regression guard and does not discriminate**: for every
    /// input it drives — asset subject, `SourceColor` evidence, asset present —
    /// the `b99c328` body behaves identically, so it passes on the pre-change
    /// tree (agent review 2 N-1). §9 clause 13 is discharged by
    /// `in1b_a_non_colour_incident_resolves_without_a_document_check` alone.
    /// The contract sets the precedent for saying so out loud: §4 rule 8 says
    /// the same of item 20.
    #[test]
    fn in1b_a_source_colour_claim_is_still_verified() {
        let probed = in1_untagged_webm_probe();
        let incident = in1b_incident(in1_observation(
            &ColorSourceError::UnknownPrimaries,
            &probed,
        ));
        assert_eq!(incident.code.code(), "unknown_source_primaries");
        assert_eq!(incident.subject, IncidentSubject::Asset(AssetId(1)));

        // Nothing has been applied, so `applied` is refused by code.
        let unmodified = in1b_asset_document(probed.clone(), false);
        let refusal =
            verify_claimed_outcome(&incident, &unmodified, ResolveIncidentOutcome::Applied)
                .expect("an unmodified document does not carry the recovery");
        let structured = refusal.structured_content.unwrap();
        assert_eq!(structured["code"], "incident_not_applied");
        assert_eq!(structured["field"], "color_description");
        assert_eq!(
            structured["allowed"],
            "provenance=agent_assumption with assumed_from present"
        );

        // The revert claim against the same document is accepted: the probed
        // bytes are what the asset carries and nothing is left to revert.
        assert!(
            verify_claimed_outcome(&incident, &unmodified, ResolveIncidentOutcome::Reverted)
                .is_none()
        );

        // After the recovery lands, the opposite claim is the refused one.
        let applied = in1b_asset_document(
            ColorDescription {
                provenance: ColorProvenance::AgentAssumption,
                ..probed.clone()
            },
            true,
        );
        assert!(
            verify_claimed_outcome(&incident, &applied, ResolveIncidentOutcome::Applied).is_none()
        );
        let structured =
            verify_claimed_outcome(&incident, &applied, ResolveIncidentOutcome::Reverted)
                .expect("an applied assumption is not a revert")
                .structured_content
                .unwrap();
        assert_eq!(structured["code"], "incident_not_reverted");

        // `explained` never reads the document, for any code.
        assert!(
            verify_claimed_outcome(&incident, &applied, ResolveIncidentOutcome::Explained)
                .is_none()
        );
    }

    /// `IN1b` §6.1 rule 3 and §9 clause 13, the half Part B adds: every other
    /// code records its outcome with **no** document check and no refusal.
    ///
    /// The document handed in is empty, so a check of any kind would refuse;
    /// the contract's own example is used — an `operation_bounds` incident on
    /// a `Clip` subject — and the four non-asset subject shapes are walked
    /// beside it, because §3.8 break 5's `let … else` would have answered
    /// `None` for those by accident rather than by rule.
    #[test]
    fn in1b_a_non_colour_incident_resolves_without_a_document_check() {
        let empty = Document::default();
        assert!(empty.media_pool.is_empty());

        let bounds = in1b_incident(IncidentObservation {
            code: kinewright_core::IncidentCode::Operation(kinewright_core::IncidentFamily::Bounds),
            subject: IncidentSubject::Clip(ClipId(4)),
            observed: "clip 4 is outside the timeline".to_owned(),
            allowed: None,
            evidence: IncidentEvidence::OpError {
                family: kinewright_core::IncidentFamily::Bounds,
                op_number: Some(1),
                message: "clip 4 is outside the timeline".to_owned(),
            },
            revision: TimelineRevision(1),
            name: None,
            transient: false,
        });
        assert_eq!(bounds.code.code(), "operation_bounds");
        for outcome in [
            ResolveIncidentOutcome::Applied,
            ResolveIncidentOutcome::Reverted,
            ResolveIncidentOutcome::Explained,
        ] {
            assert!(
                verify_claimed_outcome(&bounds, &empty, outcome).is_none(),
                "an operation_bounds incident has no document claim to verify"
            );
        }

        // An asset-subject incident whose code is not a colour one is recorded
        // the same way: the code decides, not the subject.
        for subject in [
            IncidentSubject::Asset(AssetId(1)),
            IncidentSubject::Track(TrackId(2)),
            IncidentSubject::Chain(AudioChain::Master),
            IncidentSubject::ExportJob,
            IncidentSubject::Project,
            IncidentSubject::Agent,
        ] {
            let incident = in1b_incident(IncidentObservation {
                code: kinewright_core::IncidentCode::Rejection(
                    kinewright_core::RejectionIncident::ProjectSave,
                ),
                subject,
                observed: "could not write the project file".to_owned(),
                allowed: None,
                evidence: IncidentEvidence::ProjectSave {
                    reason: "could not write the project file".to_owned(),
                },
                revision: TimelineRevision(1),
                name: None,
                transient: false,
            });
            assert!(
                verify_claimed_outcome(&incident, &empty, ResolveIncidentOutcome::Applied)
                    .is_none(),
                "{subject:?} carries no colour claim"
            );
        }

        // The discriminating case: the asset subject **and** a probed
        // description, with a code that is not a colour one. Evidence follows
        // the code (`IN1b` §3.4 rule 24), so no producer builds this pair; it
        // is built here deliberately, because it is the only input on which
        // "match the code" and "match the subject and the evidence" disagree,
        // and §6.1 rule 2 says the code decides.
        let off_rule = in1b_incident(IncidentObservation {
            code: kinewright_core::IncidentCode::Media(
                kinewright_core::MediaIncident::BackendUnclassified,
            ),
            subject: IncidentSubject::Asset(AssetId(1)),
            observed: "media backend error".to_owned(),
            allowed: None,
            evidence: IncidentEvidence::SourceColor {
                probed: in1_untagged_webm_probe(),
                assumption: None,
            },
            revision: TimelineRevision(1),
            name: None,
            transient: false,
        });
        assert!(
            verify_claimed_outcome(
                &off_rule,
                &in1b_asset_document(ColorDescription::default(), false),
                ResolveIncidentOutcome::Applied
            )
            .is_none(),
            "a non-colour code is recorded even when the subject and evidence would answer"
        );
    }

    /// IN1 §8 rules 4–5: the six categories mirror, `cost_usd` lands as whole
    /// millionths, and a category nobody reported stays honestly absent.
    #[test]
    fn in1_an_agent_cost_event_mirrors_into_incident_telemetry() {
        let mut telemetry = IncidentTelemetry::default();
        mirror_agent_cost(
            &mut telemetry,
            &AgentEvent::Cost {
                input_tokens: 1_200,
                cached_input_tokens: Some(400),
                cache_creation_input_tokens: None,
                output_tokens: 300,
                reasoning_output_tokens: Some(64),
                cost_usd: Some(0.012_345_6),
            },
        );
        assert_eq!(telemetry.input_tokens, Some(1_200));
        assert_eq!(telemetry.cached_input_tokens, Some(400));
        assert_eq!(telemetry.cache_creation_input_tokens, None);
        assert_eq!(telemetry.output_tokens, Some(300));
        assert_eq!(telemetry.reasoning_output_tokens, Some(64));
        assert_eq!(telemetry.cost_usd_millionths, Some(12_346));
        assert_eq!(telemetry.tool_calls, 0);

        // A harness that reports no dollar figure -- Codex -- leaves it absent
        // rather than zero.
        let mut telemetry = IncidentTelemetry::default();
        mirror_agent_cost(
            &mut telemetry,
            &AgentEvent::Cost {
                input_tokens: 1,
                cached_input_tokens: None,
                cache_creation_input_tokens: None,
                output_tokens: 2,
                reasoning_output_tokens: None,
                cost_usd: None,
            },
        );
        assert_eq!(telemetry.cost_usd_millionths, None);

        // Every other event leaves the telemetry untouched.
        let mut telemetry = IncidentTelemetry::default();
        mirror_agent_cost(&mut telemetry, &AgentEvent::Done);
        assert_eq!(telemetry, IncidentTelemetry::default());
    }

    /// IN1 §6.6 rule 26: the served quad does **not** move for the sixteenth
    /// consecutive measurement, because `get_incidents` and `resolve_incident`
    /// are registry-only capabilities and `served_tools()` filters
    /// `capability_tools()` by `COMPACT_TOOL_NAMES`, which IN1 does not touch.
    ///
    /// The registry sextuple does move, and is re-pinned to IN1 §6.6 rule 27's
    /// measured `140 / 54 / 86 / 1 551 301 / 1 407 012 / 121 315`. The two
    /// capabilities are exactly probe-2's `+2 484 / +1 302 / +857`, pinned one
    /// by one in
    /// `in1_the_two_capabilities_are_registry_only_and_cost_their_measured_bytes`;
    /// the rest of the growth is `MediaAsset::assumed_from`'s `+8 525`.
    ///
    /// **`assumed_from` is the larger cost by a factor of three and a half, and
    /// every schema-visible byte of it is paid 55 times**: `MediaAsset`'s
    /// `JsonSchema` is inlined into the 54 generated operation tools and into
    /// `apply_edit_plan`. That is why the field carries a one-sentence doc
    /// comment with its reasoning in `//` comments beside it, and why this pin
    /// is the thing that fails if the sentence ever grows.
    ///
    /// **Pin site 1 of 3 (`IN1b` §6.4 rules 7–8, erratum `IN1b`-R3).** Part B
    /// moved neither the quad nor the sextuple; **IN2 Part A moves the
    /// sextuple and not the quad**; and **IN2B Part B rewords two texts and
    /// re-pins the sextuple**, for the **nineteenth** consecutive
    /// measurement of the served surface. IN2 adds no served tool, no
    /// `Operation` variant and no `Document`-bearing schema, and
    /// `served_tools()` still filters `capability_tools()` by
    /// `COMPACT_TOOL_NAMES`, which IN2 does not touch — so `7 / 5 660 /
    /// 3 510 / 998` is unchanged below.
    ///
    /// **The sextuple is re-pinned to `141 / 54 / 87 / 1 552 503 / 1 407 480 /
    /// 121 892`, and it carries its decomposition** (IN2 §0.4 n, §6.4
    /// rule 11), because the three byte figures are a function of description
    /// text the contract deliberately does not fix. Measured against `IN1b`'s
    /// `1 551 301 / 1 407 012 / 121 315`, the whole move is
    /// **+1 130 / +434 / +539**:
    ///
    /// - **+434 B** of generated `ProposeFixArgs` input schema — two fields,
    ///   because the branch **is** the proposal and there is nothing to pass;
    /// - **+539 B** of `propose_fix` description text;
    /// - **+157 B** of fixed cost, which is IN2 §6.4's `+160 B` envelope — the
    ///   name, the annotations and the JSON punctuation — **less 3 B** for
    ///   §6 rule 5's three `destructive(true)` flips, each of which replaces
    ///   `false` with `true` and is one byte shorter.
    ///
    /// 157 + 434 + 539 = 1 130, which is the whole of the growth: nothing else
    /// in the registry moved.
    ///
    /// **IN2B Part B re-pins the three byte figures to `1 552 503 / 1 407 480
    /// / 121 892`** (`IN2B` §10 rules 1–4): the whole move is **+72 / +34 /
    /// +38**, which is exactly the two rule-1 text deltas — +38 B of
    /// `get_incidents` description text (rule 1a) into serialized and
    /// description bytes, +34 B of `include_resolved` schema text (rule 1b)
    /// into serialized and input-schema bytes — pinned one by one in
    /// `in1_the_two_capabilities_are_registry_only_and_cost_their_measured_bytes`.
    /// The arithmetic: 1 552 431 + 72 = **1 552 503**, 1 407 446 + 34 =
    /// **1 407 480**, 121 854 + 38 = **121 892**. Counts stay `141 / 54 /
    /// 87`: no new capability, no new tool.
    ///
    /// **Perf follow-up:** `served_tools()` no longer filters
    /// `capability_tools()`; it builds the same 7 descriptors directly from
    /// the shared compact authority (`compact_*_tool`), served from a
    /// `OnceLock` cache. The pins below are unchanged — that is the proof
    /// the refactor is byte-for-byte — and
    /// `served_tools_equal_serialized_filtered_registry` pins the equality
    /// explicitly.
    ///
    /// **MO1 Part A re-pins the three byte figures for the model-field
    /// growth** (MO1 R21 — tangent, `enabled`, `enabled_curve` and `Image`
    /// fields grow shared `$defs`; transform descriptor rows cost description
    /// bytes only). Per-commit deltas, each measured as the whole move with
    /// nothing else in the commit:
    ///
    /// - **A2a (R6 tangents): +26 895 / +26 895 / +0.** The two reserved
    ///   `Keyframe` fields (`tangent_in`, `tangent_out`, each an integer with
    ///   its doc comment in the shared `$defs`) land in every tool whose
    ///   input schema embeds a curve. The arithmetic: 1 552 503 + 26 895 =
    ///   **1 579 398**, 1 407 480 + 26 895 = **1 434 375**, 121 892 + 0 =
    ///   **121 892** (field docs live in input schemas, not tool
    ///   descriptions). Served quad unchanged (`7 / 5 660 / 3 510 / 998` —
    ///   served tools embed no `Keyframe`). Counts stay `141 / 54 / 87`: no
    ///   new capability, no new tool. The full per-embedding-tool derivation
    ///   and M36 rows land in A4 with the R21 sextuple re-pin.
    ///
    /// - **A2b (R1 transform rows): +1 765 / +0 / +1 765.** The eight new
    ///   `transform` descriptor rows cost description bytes only:
    ///   `Effect.parameters` is an untyped map (the AU2 Part A precedent),
    ///   so no input schema moves — only the effect documentation text
    ///   grows, which serialized bytes include. The arithmetic:
    ///   1 579 398 + 1 765 = **1 581 163**, 1 434 375 + 0 = **1 434 375**,
    ///   121 892 + 1 765 = **123 657**. Served quad and counts unchanged.
    ///
    /// - **A2c (R4 per-effect enable): +37 125 / +37 125 / +0.** The two new
    ///   `Effect` fields (`enabled`, `enabled_curve`) land in the shared
    ///   `$defs` of every tool embedding an effect. The arithmetic:
    ///   1 581 163 + 37 125 = **1 618 288**,
    ///   1 434 375 + 37 125 = **1 471 500**, 123 657 + 0 = **123 657**.
    ///   Served quad and counts unchanged.
    ///
    /// - **A2d (R5 clip enable): +32 615 / +32 615 / +0.** The two new `Clip`
    ///   fields (`enabled`, `enabled_curve`) land in the shared `$defs` of
    ///   every tool embedding a clip. The arithmetic:
    ///   1 618 288 + 32 615 = **1 650 903**,
    ///   1 471 500 + 32 615 = **1 504 115**, 123 657 + 0 = **123 657**.
    ///   Served quad and counts unchanged.
    ///
    /// - **A2e (R7 stills kind): +13 664 / +13 664 / +0.** The fourth
    ///   `MediaKind` variant (`Image`) lands in the enum `$defs` of every
    ///   tool embedding an asset kind. The arithmetic:
    ///   1 650 903 + 13 664 = **1 664 567**,
    ///   1 504 115 + 13 664 = **1 517 779**, 123 657 + 0 = **123 657**.
    ///   Served quad and counts unchanged.
    ///
    /// - **A4a (R15/R16 single-key mutators): +51 767 / +51 133 / +292.**
    ///   Two generated mutators plus the two new `oneOf` branches in the one
    ///   inspector tool that embeds the whole `Operation` schema
    ///   (`apply_edit_plan`, measured before/after on the stashed tree):
    ///   `upsert_effect_keyframe` 25 231 / 24 914 / 146,
    ///   `remove_effect_keyframe` 25 229 / 24 912 / 146, `apply_edit_plan`
    ///   +1 307 / +1 307 / +0. The arithmetic:
    ///   1 664 567 + 51 767 = **1 716 334**,
    ///   1 517 779 + 51 133 = **1 568 912**,
    ///   123 657 + 292 = **123 949**. Counts `143 / 56 / 87`. Served quad
    ///   unchanged (`7 / 5 660 / 3 510 / 998`) — the twentieth consecutive
    ///   measurement, and the first whose counter moves for a registry-only
    ///   MO1 addition rather than an IN2 one.
    ///
    /// - **A4b (R17/R18 toggles): +77 382 / +76 452 / +427.** Three
    ///   generated mutators plus the three new `oneOf` branches in
    ///   `apply_edit_plan` (51 016 → 52 689 serialized, 50 628 → 52 301
    ///   input, measured against the A4a tree):
    ///   `set_effect_enabled` 25 190 / 24 881 / 142, `set_clip_enabled`
    ///   25 119 / 24 814 / 140, `set_clip_enabled_curve` 25 400 / 25 084 /
    ///   145, `apply_edit_plan` +1 673 / +1 673 / +0. The arithmetic:
    ///   1 716 334 + 77 382 = **1 793 716**,
    ///   1 568 912 + 76 452 = **1 645 364**,
    ///   123 949 + 427 = **124 376**. Counts `146 / 59 / 87`. Served quad
    ///   unchanged — still the twentieth measurement (one Part-A series).
    ///
    /// - **A4c (R19 copy): +26 616 / +26 303 / +144.** One generated
    ///   mutator plus its `oneOf` branch in `apply_edit_plan` (52 689 →
    ///   53 743 serialized, 52 301 → 53 355 input, measured against the A4b
    ///   tree): `copy_clip_attributes` 25 562 / 25 249 / 144,
    ///   `apply_edit_plan` +1 054 / +1 054 / +0. The arithmetic:
    ///   1 793 716 + 26 616 = **1 820 332**,
    ///   1 645 364 + 26 303 = **1 671 667**,
    ///   124 376 + 144 = **124 520**. Counts `147 / 60 / 87`. Served quad
    ///   unchanged — still the twentieth measurement.
    ///
    /// - **A4d (R21 derivation).** The A2 model-field growth, measured per
    ///   embedding tool exactly as AU4 E20 did — per-tool bytes diffed
    ///   between the A1 tree and this tree over the 141 common tools: 85
    ///   tools embed none of the grown types (+0); 55 embed the full grown
    ///   set at +2,001 B serialized and input each, split tangents +489 ×
    ///   55 = 26,895, Effect enable +675 × 55 = 37,125, Clip enable +593 ×
    ///   55 = 32,615, Image +244 × 55; `search_media` embeds only
    ///   `MediaKind` (+244 — its args carry `kind: Option<MediaKind>` and
    ///   nothing grown), closing Image at +244 × 56 = 13,664; and the five
    ///   effect-vocabulary tools (`add_effect`, `set_effect_param`,
    ///   `set_effect_keyframes`, `clear_effect_keyframes`, `insert_effect`)
    ///   carry the transform rows at +353 B of description each (5 × 353 =
    ///   1,765 — the whole A2b move). Every quotient divides exactly and
    ///   the parts sum to the pinned per-commit totals; `apply_edit_plan`'s
    ///   extra +4,034/+4,034/+0 over the same span is the six A4 `oneOf`
    ///   branches, derived per-commit above.
    ///
    /// - **Review round (F6 doc text): −626 / −854 / +228.** The
    ///   `CopyClipAttributes` opening clause (+228 B description) and the
    ///   shorter `Clip.enabled_curve` doc (−854 B of embedded `$defs`
    ///   description across the tools embedding `Clip`, isolated by
    ///   re-measuring with the old doc restored). The arithmetic:
    ///   1 820 332 − 626 = **1 819 706**,
    ///   1 671 667 − 854 = **1 670 813**,
    ///   124 520 + 228 = **124 748**. Counts `147 / 60 / 87`. Served quad
    ///   unchanged — still the twentieth measurement.
    ///
    /// - **MO1 Part C (R20 `plan_motion`): +2 297 / +1 337 / +802.** One
    ///   registry-only planner, pinned one by one in
    ///   `mo1_plan_motion_costs_its_measured_row`: +1 337 B of generated
    ///   `MotionPlanArgs` input schema (revision, clip, six-way preset enum,
    ///   replace), +802 B of description text, +158 B of fixed row cost —
    ///   the M36 envelope rule, 147 B plus the 11 bytes of `plan_motion`.
    ///   The arithmetic: 1 337 + 802 + 158 = 2 297, and
    ///   1 819 706 + 2 297 = **1 822 003**,
    ///   1 670 813 + 1 337 = **1 672 150**,
    ///   124 748 + 802 = **125 550**. Counts `148 / 60 / 88`. Served quad
    ///   unchanged (`7 / 5 660 / 3 510 / 998`) — the twenty-first
    ///   consecutive measurement, and the first whose counter moves for a
    ///   Part C addition.
    ///
    /// - **MO2 A1 (R1–R4 model): +70 820 / +68 930 / +1 890.** No tool, no
    ///   operation; the 61 tools that embed the `Clip` `$defs` grow by
    ///   1 130 B of input schema each — the `BlendMode` def +212, the
    ///   `SolidColor` def +335, the `Clip.blend_mode` property +129 and the
    ///   `adjustment` / `solid` `ClipContent` branches +454 (61 × 1 130 =
    ///   68 930) — and `add_transition` / `remove_transition` each list the
    ///   twelve push/slide/wipe rows at +945 B of description (2 × 945 =
    ///   1 890), isolated by deleting each piece from the dumped registry.
    ///   The arithmetic: 1 822 003 + 70 820 = **1 892 823**,
    ///   1 672 150 + 68 930 = **1 741 080**, 125 550 + 1 890 = **127 440**.
    ///   Counts `148 / 60 / 88`. Served quad unchanged.
    ///
    /// - **MO2 A3 (R8 operations): +107 698 / +105 762 / +1 273.** Four
    ///   generated mutators, each carrying the full shared `$defs`:
    ///   `set_clip_blend_mode` 26 475 / 25 946 / 361, `add_adjustment_clip`
    ///   26 658 / 26 076 / 414, `add_solid_clip` 26 545 / 26 051 / 331 and
    ///   `set_solid_color` 26 268 / 25 937 / 167 (sum 105 946 / 104 010 /
    ///   1 273), plus their four `oneOf` branches in `apply_edit_plan`
    ///   (+1 752 input). The arithmetic: 1 892 823 + 107 698 =
    ///   **2 000 521**, 1 741 080 + 105 762 = **1 846 842**, 127 440 +
    ///   1 273 = **128 713**. Counts `152 / 64 / 88` — Part A's `(4,4,0)`.
    ///   Served quad unchanged (`7 / 5 660 / 3 510 / 998`) — the
    ///   twenty-second consecutive measurement.
    ///
    /// - **MO2 A-fix (review 1 nit): +21 / 0 / +21.** `set_clip_speed`'s
    ///   speedless list names adjustments and solids beside titles and
    ///   freeze frames, matching `SpeedOnNonMediaClip` (`"Titles and freeze
    ///   frames"` → `"Titles, freeze frames, adjustments and solids"`, +21 B
    ///   of description). The arithmetic: 2 000 521 + 21 = **2 000 542**,
    ///   input schema unchanged at **1 846 842**, 128 713 + 21 =
    ///   **128 734**. Counts `152 / 64 / 88`; served quad unchanged.
    ///
    /// - **MO2 Part B (R24 `preview_solo`): +2 412 / +1 550 / +703.** One
    ///   registry-only inspector, pinned in
    ///   `mo2_preview_solo_costs_its_measured_row`: +1 550 B of generated
    ///   `SoloArgs` input schema, +703 B of description, +159 B of fixed row
    ///   cost (147 B plus the 12 bytes of `preview_solo`). The arithmetic:
    ///   2 000 542 + 2 412 = **2 002 954**, 1 846 842 + 1 550 =
    ///   **1 848 392**, 128 734 + 703 = **129 437**. Counts `153 / 64 / 89` —
    ///   Part B's `(1,0,1)`. Served quad unchanged (`7 / 5 660 / 3 510 /
    ///   998`) — the twenty-third consecutive measurement.
    ///
    /// - **IX1 (ruling 25, track names): +2 210 / +2 210 / 0.** The optional
    ///   `Track.name` adds 34 B to each of the 64 generated operation input
    ///   schemas opened by `get_capability` and to the registry's `apply_edit_plan`
    ///   schema. `Document.imported_from` adds no schema bytes. Registry
    ///   totals are **2 005 164 / 1 850 602 / 129 437** and the served quad
    ///   stays **7 / 5 660 / 3 510 / 998**.
    /// - **IX1 stage 2a: +1 832 / +996 / +506.** Two inspectors and the
    ///   estimated-source relink description move the registry only.
    #[test]
    fn served_surface_is_small_and_keeps_the_internal_registry_discoverable() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let served = KinewrightMcp::served_tools().unwrap();
        let names = served
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>();
        assert_eq!(names, crate::runtime::COMPACT_TOOL_NAMES);

        let registry_metrics = ToolSurfaceMetrics::measure(&registry);
        let served_metrics = ToolSurfaceMetrics::measure(&served);
        println!("registry={registry_metrics:?} served={served_metrics:?}");
        assert_eq!(
            registry_metrics.tool_count,
            operation_tools().unwrap().len()
                + crate::schema::INSPECTOR_TOOL_NAMES.len()
                + crate::dialogue_tools::TOOL_NAMES.len()
        );
        assert_eq!(served_metrics.tool_count, 7);
        assert!(served_metrics.tool_count < registry_metrics.tool_count / 4);
        assert!(served_metrics.serialized_bytes < registry_metrics.serialized_bytes / 4);
        assert_eq!(
            (
                registry_metrics.serialized_bytes,
                served_metrics.serialized_bytes
            ),
            (1_988_527, 5_660),
            "registry={registry_metrics:?} served={served_metrics:?}"
        );
        assert_eq!(
            registry_metrics.input_schema_bytes, 1_832_032,
            "registry={registry_metrics:?}"
        );
        assert_eq!(
            registry_metrics.description_bytes, 130_903,
            "registry={registry_metrics:?}"
        );
        assert_eq!(
            (
                served_metrics.tool_count,
                served_metrics.serialized_bytes,
                served_metrics.input_schema_bytes,
                served_metrics.description_bytes
            ),
            (7, 5_660, 3_510, 998),
            "served={served_metrics:?}"
        );

        let catalog = capabilities(&registry);
        assert!(
            catalog
                .iter()
                .any(|capability| capability.name == "split_clip")
        );
        assert!(
            catalog
                .iter()
                .any(|capability| capability.name == "get_timeline_storyboard")
        );
    }

    #[test]
    fn compact_prepare_and_commit_is_revision_gated_and_atomic() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::configured(
            core.clone(),
            playback,
            analysis,
            None,
            ConfirmationBroker::default(),
            true,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
        );
        let prepared = service
            .call_blocking(
                CallToolRequestParams::new("prepare_edit_plan").with_arguments(
                    json!({
                        "expected_revision": 0,
                        "operations": [{"op": "split_clip", "clip": 1, "at": 30}]
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(prepared.is_error, Some(false));
        let prepared = prepared.structured_content.unwrap();
        assert_eq!(prepared["preview"]["operation_count"], 1);
        assert_eq!(prepared["preview"]["before_clips"], 1);
        assert_eq!(prepared["preview"]["after_clips"], 2);

        let Event::QueryResult(QueryResult::Document(before_commit)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected document query result");
        };
        assert_eq!(before_commit.tracks[0].clips.len(), 1);

        let committed = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({
                        "plan_id": prepared["plan_id"],
                        "expected_revision": 0
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(committed.is_error, Some(false));
        let Event::QueryResult(QueryResult::Snapshot { revision, document }) =
            core.request(Command::Query(Query::Snapshot)).unwrap()
        else {
            panic!("expected snapshot query result");
        };
        assert_eq!(revision, TimelineRevision(1));
        assert_eq!(document.tracks[0].clips.len(), 2);

        let duplicate = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({
                        "plan_id": prepared["plan_id"],
                        "expected_revision": 0
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(duplicate.is_error, Some(true));
    }

    #[test]
    fn compact_capability_dispatcher_opens_and_invokes_existing_inspectors() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::configured(
            core,
            playback,
            analysis,
            None,
            ConfirmationBroker::default(),
            true,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
        );
        let opened = service
            .call_blocking(
                CallToolRequestParams::new("get_capability").with_arguments(
                    json!({"name": "get_clip_info"})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(opened.is_error, Some(false));
        assert_eq!(
            opened.structured_content.unwrap()["invocation"],
            "invoke_capability"
        );

        let invoked = service
            .call_blocking(
                CallToolRequestParams::new("invoke_capability").with_arguments(
                    json!({
                        "name": "get_clip_info",
                        "arguments": {"clip_id": 1}
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(invoked.is_error, Some(false));
        assert!(
            invoked.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("clip 1")
        );
    }

    #[test]
    fn compact_agent_plan_operations_decode_without_a_rust_enum_envelope() {
        let decoded = decode_plan_operation_value(json!({
            "op": "split_clip",
            "clip": 1,
            "at": 30
        }))
        .unwrap();
        assert_eq!(
            decoded,
            Operation::SplitClip {
                clip: ClipId(1),
                at: TimeCode(30),
            }
        );
        let snake_envelope = decode_plan_operation_value(json!({"add_marker": {"marker": {
            "id": 1, "position": 30, "label": "proof", "color_token": 0
        }}}))
        .unwrap();
        assert!(matches!(snake_envelope, Operation::AddMarker { .. }));
    }

    #[test]
    fn storyboard_sampling_is_bounded_uniform_and_includes_visible_edges() {
        assert_eq!(
            storyboard_sample_frames(&(TimeCode(0)..TimeCode(10)), 4),
            [TimeCode(0), TimeCode(3), TimeCode(6), TimeCode(9)]
        );
        assert_eq!(
            storyboard_sample_frames(&(TimeCode(0)..TimeCode(10)), 1),
            [TimeCode(4)]
        );
    }

    #[test]
    fn contact_sheet_preserves_cells_and_uses_a_dark_opaque_gutter() {
        let red = kinewright_core::RgbaImage {
            width: 2,
            height: 1,
            pixels: vec![255, 0, 0, 255, 255, 0, 0, 255],
        };
        let blue = kinewright_core::RgbaImage {
            width: 2,
            height: 1,
            pixels: vec![0, 0, 255, 255, 0, 0, 255, 255],
        };
        let sheet = compose_contact_sheet(&[red, blue]).unwrap();
        assert_eq!(sheet.width, 2 * 2 + STORYBOARD_GUTTER);
        assert_eq!(sheet.height, 1);
        assert_eq!(&sheet.pixels[..4], &[255, 0, 0, 255]);
        let gutter = 2_usize * 4;
        assert_eq!(&sheet.pixels[gutter..gutter + 4], &[16, 16, 16, 255]);
        let blue_start = usize::try_from(2 + STORYBOARD_GUTTER).unwrap() * 4;
        assert_eq!(&sheet.pixels[blue_start..blue_start + 4], &[0, 0, 255, 255]);
    }

    #[test]
    fn rgba_difference_reports_full_range_and_rejects_mismatched_images() {
        let black = kinewright_core::RgbaImage {
            width: 1,
            height: 1,
            pixels: vec![0, 0, 0, 255],
        };
        let white = kinewright_core::RgbaImage {
            width: 1,
            height: 1,
            pixels: vec![255, 255, 255, 255],
        };
        let mismatched = kinewright_core::RgbaImage {
            width: 2,
            height: 1,
            pixels: vec![0; 8],
        };
        assert_eq!(
            rgba_mean_absolute_difference_basis_points(&black, &black),
            Some(0)
        );
        assert_eq!(
            rgba_mean_absolute_difference_basis_points(&black, &white),
            Some(10_000)
        );
        assert_eq!(
            rgba_mean_absolute_difference_basis_points(&black, &mismatched),
            None
        );
    }

    #[test]
    fn source_storyboard_maps_cells_to_exact_source_frames_without_mutating_timeline() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let before = service.document().unwrap();
        let result = service
            .call_blocking(
                CallToolRequestParams::new("get_source_storyboard").with_arguments(
                    json!({
                        "asset_id": 1,
                        "range": {"start": 10, "end": 50},
                        "frame_count": 4,
                        "max_width": 64
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        assert!(
            result
                .content
                .iter()
                .any(|block| block.as_image().is_some())
        );
        let manifest = result.structured_content.unwrap();
        assert_eq!(manifest["timeline_revision"], 0);
        assert_eq!(manifest["asset_id"], 1);
        assert_eq!(manifest["source_range"], json!({"start": 10, "end": 50}));
        assert_eq!(manifest["sheet"], json!({"width": 20, "height": 2}));
        let cells = manifest["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 4);
        assert_eq!(
            cells
                .iter()
                .map(|cell| cell["source_frame"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [10, 23, 36, 49]
        );
        for cell in cells {
            assert_eq!(cell["asset_id"], 1);
            assert_eq!(cell["source_range"], json!({"start": 10, "end": 50}));
        }
        assert_eq!(&*service.document().unwrap(), &*before);
    }

    #[test]
    fn source_storyboard_rejects_missing_nonvideo_and_invalid_requests() {
        let (core, playback, analysis) = fixture();
        core.request(Command::Do(Operation::AddAsset {
            asset: MediaAsset {
                remote_locator: None,
                id: AssetId(2),
                path: PathBuf::from("fixture.wav"),
                name: "fixture audio".to_owned(),
                duration: TimeCode(60),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::Audio,
                resolution: None,
                source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
                color_description: kinewright_core::ColorDescription::default(),
                assumed_from: None,
            },
        }))
        .unwrap();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        for args in [
            SourceStoryboardArgs {
                asset_id: AssetId(999),
                range: None,
                frame_count: None,
                max_width: None,
            },
            SourceStoryboardArgs {
                asset_id: AssetId(2),
                range: None,
                frame_count: None,
                max_width: None,
            },
            SourceStoryboardArgs {
                asset_id: AssetId(1),
                range: Some(TranscriptRangeArgs {
                    start: TimeCode(40),
                    end: TimeCode(40),
                }),
                frame_count: None,
                max_width: None,
            },
            SourceStoryboardArgs {
                asset_id: AssetId(1),
                range: Some(TranscriptRangeArgs {
                    start: TimeCode(0),
                    end: TimeCode(61),
                }),
                frame_count: None,
                max_width: None,
            },
            SourceStoryboardArgs {
                asset_id: AssetId(1),
                range: None,
                frame_count: Some(STORYBOARD_MAX_FRAMES + 1),
                max_width: None,
            },
            SourceStoryboardArgs {
                asset_id: AssetId(1),
                range: None,
                frame_count: None,
                max_width: Some(THUMBNAIL_MAX_WIDTH + 1),
            },
        ] {
            let result = service.source_storyboard(&args).unwrap();
            assert_eq!(result.is_error, Some(true));
        }
    }

    #[test]
    fn source_storyboard_is_internal_registry_capability_not_compact_tool() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        assert!(
            registry
                .iter()
                .any(|tool| tool.name == "get_source_storyboard")
        );
        let served = KinewrightMcp::served_tools().unwrap();
        assert!(
            served
                .iter()
                .all(|tool| tool.name != "get_source_storyboard")
        );
    }

    #[test]
    fn cut_neighborhoods_maps_exact_cut_edges_and_does_not_mutate() {
        let (core, playback, analysis) = fixture();
        core.request(Command::Do(Operation::SplitClip {
            clip: ClipId(1),
            at: TimeCode(20),
        }))
        .unwrap();
        core.request(Command::Do(Operation::SplitClip {
            clip: ClipId(2),
            at: TimeCode(40),
        }))
        .unwrap();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let before = service.document().unwrap();
        let result = service
            .cut_neighborhoods(&CutNeighborhoodsArgs {
                track_id: TrackId(1),
                frames_before: Some(1),
                frames_after: Some(3),
                cut_offset: None,
                cut_count: None,
                maximum_secondary_change_basis_points: None,
                max_width: Some(64),
            })
            .unwrap();

        assert_eq!(result.is_error, Some(false));
        assert!(
            result
                .content
                .iter()
                .any(|block| block.as_image().is_some())
        );
        let manifest = result.structured_content.unwrap();
        assert_eq!(manifest["timeline_revision"], 2);
        assert_eq!(manifest["track_id"], 1);
        assert_eq!(manifest["total_cut_count"], 2);
        assert_eq!(manifest["returned_cut_count"], 2);
        assert_eq!(manifest["clean"], true);
        assert_eq!(manifest["issue_count"], 0);
        assert_eq!(manifest["sheet"], json!({"width": 20, "height": 8}));
        let cells = manifest["cells"].as_array().unwrap();
        assert_eq!(
            cells
                .iter()
                .map(|cell| cell["project_frame"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            [19, 20, 21, 22, 39, 40, 41, 42]
        );
        assert_eq!(cells[0]["side"], "outgoing");
        assert_eq!(cells[4]["side"], "outgoing");
        assert!(cells[1..4].iter().all(|cell| cell["side"] == "incoming"));
        assert!(cells[5..8].iter().all(|cell| cell["side"] == "incoming"));
        assert_eq!(&*service.document().unwrap(), &*before);
    }

    #[test]
    fn cut_neighborhoods_blocks_a_secondary_change_inside_the_incoming_handle() {
        let (core, playback, _) = fixture();
        core.request(Command::Do(Operation::SplitClip {
            clip: ClipId(1),
            at: TimeCode(20),
        }))
        .unwrap();
        let black = RgbaImage {
            width: 2,
            height: 2,
            pixels: [0, 0, 0, 255].repeat(4),
        };
        let white = RgbaImage {
            width: 2,
            height: 2,
            pixels: [255, 255, 255, 255].repeat(4),
        };
        let analysis = Arc::new(NoopMedia {
            thumbnail_frames: BTreeMap::from([
                (TimeCode(20), black.clone()),
                (TimeCode(21), black),
                (TimeCode(22), white),
            ]),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let result = service
            .cut_neighborhoods(&CutNeighborhoodsArgs {
                track_id: TrackId(1),
                frames_before: Some(1),
                frames_after: Some(3),
                cut_offset: None,
                cut_count: Some(1),
                maximum_secondary_change_basis_points: Some(1_200),
                max_width: Some(64),
            })
            .unwrap();

        assert_eq!(result.is_error, Some(false));
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .starts_with("CUT EDGE REVIEW FAILED")
        );
        let manifest = result.structured_content.unwrap();
        assert_eq!(manifest["clean"], false);
        assert_eq!(manifest["issue_count"], 1);
        assert_eq!(manifest["issues"][0]["cut_frame"], 20);
        assert_eq!(manifest["issues"][0]["from_offset"], 1);
        assert_eq!(manifest["issues"][0]["to_offset"], 2);
        assert_eq!(manifest["issues"][0]["change_basis_points"], 10_000);
    }

    #[test]
    fn cut_neighborhoods_rejects_invalid_tracks_and_bounds() {
        let (core, playback, analysis) = fixture();
        core.request(Command::Do(Operation::AddTrack {
            track: Track {
                id: TrackId(2),
                kind: TrackKind::Audio,
                name: None,
                sync_lock: true,
                clips: Vec::new(),
            },
        }))
        .unwrap();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        for args in [
            CutNeighborhoodsArgs {
                track_id: TrackId(999),
                frames_before: None,
                frames_after: None,
                cut_offset: None,
                cut_count: None,
                maximum_secondary_change_basis_points: None,
                max_width: None,
            },
            CutNeighborhoodsArgs {
                track_id: TrackId(2),
                frames_before: None,
                frames_after: None,
                cut_offset: None,
                cut_count: None,
                maximum_secondary_change_basis_points: None,
                max_width: None,
            },
            CutNeighborhoodsArgs {
                track_id: TrackId(1),
                frames_before: Some(0),
                frames_after: None,
                cut_offset: None,
                cut_count: None,
                maximum_secondary_change_basis_points: None,
                max_width: None,
            },
            CutNeighborhoodsArgs {
                track_id: TrackId(1),
                frames_before: None,
                frames_after: None,
                cut_offset: None,
                cut_count: Some(13),
                maximum_secondary_change_basis_points: None,
                max_width: None,
            },
            CutNeighborhoodsArgs {
                track_id: TrackId(1),
                frames_before: None,
                frames_after: None,
                cut_offset: None,
                cut_count: None,
                maximum_secondary_change_basis_points: Some(10_001),
                max_width: None,
            },
        ] {
            assert_eq!(
                service.cut_neighborhoods(&args).unwrap().is_error,
                Some(true)
            );
        }
    }

    #[test]
    fn cut_neighborhoods_is_internal_registry_capability_not_compact_tool() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        assert!(
            registry
                .iter()
                .any(|tool| tool.name == "get_cut_neighborhoods")
        );
        let served = KinewrightMcp::served_tools().unwrap();
        assert!(
            served
                .iter()
                .all(|tool| tool.name != "get_cut_neighborhoods")
        );
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn source_shot_board_segments_exact_scenes_pages_evidence_and_does_not_mutate() {
        let (core, playback, _) = fixture();
        let analysis = Arc::new(NoopMedia {
            scene_statuses: BTreeMap::from([(
                AssetId(1),
                SceneStatus::Ready(Arc::new(AssetSceneChanges {
                    asset: AssetId(1),
                    content_sha256: "fixture".to_owned(),
                    source_fps: Rational::new(30, 1).unwrap(),
                    source_frames: TimeCode(60),
                    proxy_width: 160,
                    changes: vec![
                        SceneChange {
                            source_frame: TimeCode(10),
                            confidence_basis_points: 9_100,
                        },
                        SceneChange {
                            source_frame: TimeCode(20),
                            confidence_basis_points: DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS - 1,
                        },
                        SceneChange {
                            source_frame: TimeCode(30),
                            confidence_basis_points: 8_200,
                        },
                        SceneChange {
                            source_frame: TimeCode(45),
                            confidence_basis_points: 7_300,
                        },
                    ],
                })),
            )]),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let before = service.document().unwrap();
        let result = service
            .call_blocking(
                CallToolRequestParams::new("get_source_shot_board").with_arguments(
                    json!({
                        "asset_id": 1,
                        "range": {"start": 5, "end": 50},
                        "candidate_selection": "page",
                        "candidate_offset": 1,
                        "candidate_count": 2,
                        "max_width": 64,
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        assert!(
            result
                .content
                .iter()
                .any(|block| block.as_image().is_some())
        );
        let manifest = result.structured_content.unwrap();
        assert_eq!(manifest["timeline_revision"], 0);
        assert_eq!(manifest["status"], "ready");
        assert_eq!(
            manifest["scene_confidence_threshold_basis_points"],
            DEFAULT_SCENE_CONFIDENCE_BASIS_POINTS
        );
        assert_eq!(manifest["total_candidates"], 4);
        assert_eq!(manifest["next_candidate_offset"], 3);
        assert_eq!(manifest["sheet"], json!({"width": 20, "height": 8}));
        assert_eq!(
            manifest["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|candidate| candidate["source_range"].clone())
                .collect::<Vec<_>>(),
            vec![
                json!({"start": 10, "end": 30}),
                json!({"start": 30, "end": 45})
            ]
        );
        assert_eq!(
            manifest["candidates"][0]["boundary_provenance"]["start"]["confidence_basis_points"],
            9_100
        );
        assert_eq!(
            manifest["candidates"][1]["boundary_provenance"]["end"]["confidence_basis_points"],
            7_300
        );
        let cells = manifest["cells"].as_array().unwrap();
        assert_eq!(cells.len(), 6);
        assert_eq!(
            cells
                .iter()
                .map(|cell| cell["source_frame"].as_i64().unwrap())
                .collect::<Vec<_>>(),
            vec![10, 19, 29, 30, 37, 44]
        );
        assert_eq!(
            cells[0]["candidate_id"],
            manifest["candidates"][0]["candidate_id"]
        );
        assert_eq!(
            cells[3]["candidate_id"],
            manifest["candidates"][1]["candidate_id"]
        );
        assert_eq!(&*service.document().unwrap(), &*before);

        let filtered = service
            .source_shot_board(&SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: Some(ShotBoardCandidateSelection::Page),
                candidate_offset: Some(1),
                minimum_duration_frames: Some(TimeCode(15)),
                minimum_confidence_basis_points: None,
                candidate_count: Some(1),
                max_width: Some(64),
            })
            .unwrap();
        assert_eq!(filtered.is_error, Some(false));
        let filtered_manifest = filtered.structured_content.unwrap();
        assert_eq!(filtered_manifest["minimum_duration_frames"], 15);
        assert_eq!(filtered_manifest["total_candidates"], 4);
        assert_eq!(filtered_manifest["filtered_candidates"], 3);
        assert_eq!(filtered_manifest["returned_candidates"], 1);
        assert_eq!(filtered_manifest["next_candidate_offset"], 2);
        assert_eq!(filtered_manifest["candidates"][0]["candidate_index"], 2);
        assert_eq!(
            filtered_manifest["candidates"][0]["candidate_id"],
            "asset-1-scene-30-45"
        );
        let strong_only = service
            .source_shot_board(&SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: None,
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: Some(8_000),
                candidate_count: Some(12),
                max_width: Some(64),
            })
            .unwrap();
        let strong_manifest = strong_only.structured_content.unwrap();
        assert_eq!(
            strong_manifest["scene_confidence_threshold_basis_points"],
            8_000
        );
        assert_eq!(strong_manifest["total_candidates"], 3);

        let coverage = service
            .source_shot_board(&SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: None,
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: None,
                candidate_count: Some(3),
                max_width: Some(64),
            })
            .unwrap();
        let coverage_manifest = coverage.structured_content.unwrap();
        assert_eq!(coverage_manifest["candidate_selection"], "coverage");
        assert_eq!(
            coverage_manifest["candidate_offset"],
            serde_json::Value::Null
        );
        assert_eq!(
            coverage_manifest["next_candidate_offset"],
            serde_json::Value::Null
        );
        assert_eq!(
            coverage_manifest["selected_eligible_candidate_positions"],
            json!([0, 1, 3])
        );
        assert_eq!(
            coverage_manifest["selected_candidate_indexes"],
            json!([0, 1, 3])
        );
        let coverage_ids = coverage_manifest["candidates"]
            .as_array()
            .unwrap()
            .iter()
            .map(|candidate| candidate["candidate_id"].clone())
            .collect::<Vec<_>>();
        assert_eq!(
            coverage_ids,
            vec![
                json!("asset-1-scene-0-10"),
                json!("asset-1-scene-10-30"),
                json!("asset-1-scene-45-60"),
            ]
        );
        let coverage_again = service
            .source_shot_board(&SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: Some(ShotBoardCandidateSelection::Coverage),
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: None,
                candidate_count: Some(3),
                max_width: Some(64),
            })
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(
            coverage_again["candidates"]
                .as_array()
                .unwrap()
                .iter()
                .map(|candidate| candidate["candidate_id"].clone())
                .collect::<Vec<_>>(),
            coverage_ids
        );

        let single_coverage = service
            .source_shot_board(&SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: Some(ShotBoardCandidateSelection::Coverage),
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: None,
                candidate_count: Some(1),
                max_width: Some(64),
            })
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(
            single_coverage["selected_eligible_candidate_positions"],
            json!([0])
        );
        assert_eq!(single_coverage["candidates"][0]["candidate_index"], 0);
    }

    #[test]
    fn coverage_candidate_positions_span_full_range_without_duplicates() {
        assert_eq!(coverage_candidate_positions(10, 4), vec![0, 3, 6, 9]);
        assert_eq!(coverage_candidate_positions(3, 12), vec![0, 1, 2]);
        assert_eq!(coverage_candidate_positions(10, 1), vec![0]);
        assert!(coverage_candidate_positions(0, 6).is_empty());
    }

    #[test]
    #[allow(clippy::too_many_lines)]
    fn source_shot_board_requests_pending_scene_analysis_and_reports_invalid_states() {
        let (core, playback, _) = fixture();
        let analysis = Arc::new(NoopMedia::default());
        let service = KinewrightMcp::new(
            core.clone(),
            playback,
            analysis.clone(),
            ConfirmationBroker::default(),
        );
        let pending = service
            .source_shot_board(&SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: None,
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: None,
                candidate_count: None,
                max_width: None,
            })
            .unwrap();
        assert_eq!(pending.is_error, Some(false));
        assert_eq!(pending.structured_content.unwrap()["status"], "pending");
        assert_eq!(&*analysis.scene_requests.lock().unwrap(), &[AssetId(1)]);

        let incompatible_coverage = service
            .source_shot_board(&SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: Some(ShotBoardCandidateSelection::Coverage),
                candidate_offset: Some(0),
                minimum_duration_frames: None,
                minimum_confidence_basis_points: None,
                candidate_count: None,
                max_width: None,
            })
            .unwrap();
        assert_eq!(incompatible_coverage.is_error, Some(true));
        assert!(
            incompatible_coverage.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("candidate_offset is only supported")
        );

        core.request(Command::Do(Operation::AddAsset {
            asset: MediaAsset {
                remote_locator: None,
                id: AssetId(2),
                path: PathBuf::from("fixture.wav"),
                name: "fixture audio".to_owned(),
                duration: TimeCode(60),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::Audio,
                resolution: None,
                source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
                color_description: kinewright_core::ColorDescription::default(),
                assumed_from: None,
            },
        }))
        .unwrap();
        for args in [
            SourceShotBoardArgs {
                asset_id: AssetId(2),
                range: None,
                candidate_selection: None,
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: None,
                candidate_count: None,
                max_width: None,
            },
            SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: Some(TranscriptRangeArgs {
                    start: TimeCode(10),
                    end: TimeCode(10),
                }),
                candidate_selection: None,
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: None,
                candidate_count: None,
                max_width: None,
            },
            SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: None,
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: None,
                candidate_count: Some(SHOT_BOARD_MAX_CANDIDATES + 1),
                max_width: None,
            },
            SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: None,
                candidate_offset: None,
                minimum_duration_frames: Some(TimeCode(0)),
                minimum_confidence_basis_points: None,
                candidate_count: None,
                max_width: None,
            },
            SourceShotBoardArgs {
                asset_id: AssetId(1),
                range: None,
                candidate_selection: None,
                candidate_offset: None,
                minimum_duration_frames: None,
                minimum_confidence_basis_points: Some(10_001),
                candidate_count: None,
                max_width: None,
            },
        ] {
            assert_eq!(
                service.source_shot_board(&args).unwrap().is_error,
                Some(true)
            );
        }

        let failed_analysis = Arc::new(NoopMedia {
            scene_statuses: BTreeMap::from([(
                AssetId(1),
                SceneStatus::Failed("decoder error".to_owned()),
            )]),
            ..NoopMedia::default()
        });
        let failed = KinewrightMcp::new(
            core,
            Arc::new(NoopMedia::default()),
            failed_analysis,
            ConfirmationBroker::default(),
        )
        .source_shot_board(&SourceShotBoardArgs {
            asset_id: AssetId(1),
            range: None,
            candidate_selection: None,
            candidate_offset: None,
            minimum_duration_frames: None,
            minimum_confidence_basis_points: None,
            candidate_count: None,
            max_width: None,
        })
        .unwrap();
        assert_eq!(failed.is_error, Some(true));
    }

    #[test]
    fn source_shot_board_is_internal_registry_capability_not_compact_tool() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let tool = registry
            .iter()
            .find(|tool| tool.name == "get_source_shot_board")
            .expect("source shot board is registered");
        let properties = tool
            .input_schema
            .get("properties")
            .and_then(serde_json::Value::as_object)
            .expect("source shot board schema properties");
        assert!(properties.contains_key("candidate_selection"));
        assert!(properties.contains_key("minimum_duration_frames"));
        assert!(properties.contains_key("minimum_confidence_basis_points"));
        let served = KinewrightMcp::served_tools().unwrap();
        assert!(
            served
                .iter()
                .all(|tool| tool.name != "get_source_shot_board")
        );
    }

    #[test]
    fn edit_plan_applies_atomically_and_undoes_once() {
        let (core, playback, analysis) = fixture();
        let Event::QueryResult(QueryResult::Document(original)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected document");
        };
        let service = KinewrightMcp::new(
            core.clone(),
            playback,
            analysis,
            ConfirmationBroker::default(),
        );
        let result = service
            .call_blocking(plan_request(json!([
                {"AddTrack": {"track": {"id": 2, "kind": "Video", "clips": []}}},
                {"MoveClip": {"clip": 1, "to_track": 2, "to": 0}}
            ])))
            .unwrap();
        assert_eq!(result.is_error, Some(false));
        let text = &result.content[0].as_text().unwrap().text;
        assert!(text.contains("op 1 add_track: applied"));
        assert!(text.contains("op 2 move_clip: applied"));

        let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
            panic!("expected undo result");
        };
        assert_eq!(&*doc, &*original);
    }

    #[test]
    fn successful_bulk_plan_outcomes_are_counted_instead_of_repeated() {
        let operations = (1..=48)
            .map(|id| Operation::AddMarker {
                marker: Marker {
                    id: MarkerId(id),
                    position: TimeCode(i64::try_from(id).unwrap()),
                    label: String::new(),
                    color_token: 0,
                },
            })
            .collect::<Vec<_>>();

        let rendered = render_plan_outcomes(&operations, None, None);
        assert_eq!(rendered, "applied 48 operations atomically (add_marker=48)");
    }

    #[test]
    fn capability_discovery_batches_queries_and_schema_opens() {
        let tools = KinewrightMcp::tools().unwrap();
        let found = search_capability_queries(
            &tools,
            &CapabilitySearchArgs {
                query: None,
                queries: vec!["dialogue assembly".to_owned(), "styled captions".to_owned()],
                kinds: Vec::new(),
                limit: None,
            },
        );
        assert!(
            found
                .iter()
                .any(|capability| capability.name == "plan_dialogue_assembly")
        );
        assert!(
            found
                .iter()
                .any(|capability| capability.name == "add_styled_captions")
        );

        let opened = open_capabilities(
            &tools,
            CapabilityArgs {
                name: Some("plan_dialogue_assembly".to_owned()),
                names: vec![
                    "add_styled_captions".to_owned(),
                    "plan_dialogue_assembly".to_owned(),
                ],
            },
        );
        assert_eq!(opened.is_error, Some(false));
        let structured = opened.structured_content.unwrap();
        assert_eq!(structured["capabilities"].as_array().unwrap().len(), 2);
        let serialized = serde_json::to_string(&structured).unwrap();
        assert!(serialized.contains("script"));
        assert!(serialized.contains("Punctuation becomes a hard cue-grouping"));
    }

    #[test]
    fn caption_position_avoids_the_subject_and_honors_explicit_direction() {
        assert_eq!(
            caption_position(None, Some(50)),
            Ok(TitlePosition::LowerThird)
        );
        assert_eq!(caption_position(None, Some(75)), Ok(TitlePosition::Top));
        assert_eq!(
            caption_position(Some(TitlePosition::Top), Some(20)),
            Ok(TitlePosition::Top)
        );
        assert!(caption_position(None, Some(101)).is_err());
    }

    #[test]
    fn authored_caption_path_reduces_the_dialogue_capability_surface() {
        let tools = KinewrightMcp::tools().unwrap();
        let open = |names: &[&str]| {
            open_capabilities(
                &tools,
                CapabilityArgs {
                    name: None,
                    names: names.iter().map(ToString::to_string).collect(),
                },
            )
        };
        let legacy = serde_json::to_vec(&open(&[
            "get_transcripts",
            "plan_dialogue_assembly",
            "add_styled_captions",
            "get_captions",
            "plan_caption_corrections",
            "check_dialogue_cut",
            "get_editorial_readiness",
        ]))
        .unwrap()
        .len();
        let authored = serde_json::to_vec(&open(&[
            "get_transcripts",
            "plan_dialogue_assembly",
            "add_styled_captions",
            "check_dialogue_cut",
            "get_editorial_readiness",
        ]))
        .unwrap()
        .len();

        println!("dialogue capability payload: legacy={legacy} B authored={authored} B");
        assert!(authored < legacy);
    }

    #[test]
    fn dialogue_keep_ranges_remove_qualified_silence_and_fillers() {
        let fps = Rational::new(30, 1).unwrap();
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: "dialogue.mp4".into(),
            name: "dialogue".to_owned(),
            duration: TimeCode(120),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((320, 180)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let transcript = AssetTranscript {
            asset: asset.id,
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            words: vec![
                TranscriptWord {
                    text: "Keep".to_owned(),
                    source_start: TimeCode(4),
                    source_end: TimeCode(15),
                    speaker: None,
                },
                TranscriptWord {
                    text: "Um,".to_owned(),
                    source_start: TimeCode(75),
                    source_end: TimeCode(82),
                    speaker: None,
                },
                TranscriptWord {
                    text: "going".to_owned(),
                    source_start: TimeCode(90),
                    source_end: TimeCode(105),
                    speaker: None,
                },
            ],
        };
        let silences = AssetSilences {
            asset: asset.id,
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            source_frames: asset.duration,
            threshold_dbfs_hundredths: -4_000,
            window_milliseconds: 20,
            spans: vec![SilenceSpan {
                source_start: TimeCode(20),
                source_end: TimeCode(70),
            }],
        };

        assert_eq!(
            dialogue_keep_ranges(
                &asset,
                &transcript,
                &silences,
                TimeCode(20),
                true,
                DialoguePacingSettings {
                    retained_pause: TimeCode::ZERO,
                    filler_padding: TimeCode::ZERO,
                    maximum_filler_bridge_pause: None,
                },
                TimeCode::ZERO..asset.duration,
            ),
            vec![
                TimeCode(0)..TimeCode(20),
                TimeCode(70)..TimeCode(75),
                TimeCode(82)..TimeCode(120),
            ]
        );
    }

    #[test]
    fn dialogue_keep_ranges_retain_pause_and_pad_fillers() {
        let fps = Rational::new(30, 1).unwrap();
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: "dialogue.mp4".into(),
            name: "dialogue".to_owned(),
            duration: TimeCode(120),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((320, 180)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let transcript = AssetTranscript {
            asset: asset.id,
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            words: vec![TranscriptWord {
                text: "Um".to_owned(),
                source_start: TimeCode(75),
                source_end: TimeCode(82),
                speaker: None,
            }],
        };
        let silences = AssetSilences {
            asset: asset.id,
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            source_frames: asset.duration,
            threshold_dbfs_hundredths: -4_000,
            window_milliseconds: 20,
            spans: vec![SilenceSpan {
                source_start: TimeCode(20),
                source_end: TimeCode(70),
            }],
        };

        assert_eq!(
            dialogue_keep_ranges(
                &asset,
                &transcript,
                &silences,
                TimeCode(20),
                true,
                DialoguePacingSettings {
                    retained_pause: TimeCode(6),
                    filler_padding: TimeCode(3),
                    maximum_filler_bridge_pause: None,
                },
                TimeCode::ZERO..asset.duration,
            ),
            vec![TimeCode(0)..TimeCode(23), TimeCode(85)..TimeCode(120),]
        );
    }

    #[test]
    fn dialogue_keep_ranges_never_escape_the_requested_source_envelope() {
        let fps = Rational::new(30, 1).unwrap();
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: "dialogue.mp4".into(),
            name: "dialogue".to_owned(),
            duration: TimeCode(120),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((320, 180)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let transcript = AssetTranscript {
            asset: asset.id,
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            words: vec![TranscriptWord {
                text: "Um".to_owned(),
                source_start: TimeCode(75),
                source_end: TimeCode(82),
                speaker: None,
            }],
        };
        let silences = AssetSilences {
            asset: asset.id,
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            source_frames: asset.duration,
            threshold_dbfs_hundredths: -4_000,
            window_milliseconds: 20,
            spans: vec![SilenceSpan {
                source_start: TimeCode(20),
                source_end: TimeCode(70),
            }],
        };

        assert_eq!(
            dialogue_keep_ranges(
                &asset,
                &transcript,
                &silences,
                TimeCode(20),
                true,
                DialoguePacingSettings {
                    retained_pause: TimeCode::ZERO,
                    filler_padding: TimeCode::ZERO,
                    maximum_filler_bridge_pause: None,
                },
                TimeCode(10)..TimeCode(100),
            ),
            vec![
                TimeCode(10)..TimeCode(20),
                TimeCode(70)..TimeCode(75),
                TimeCode(82)..TimeCode(100),
            ]
        );
    }

    #[test]
    fn dialogue_filler_bridge_caps_long_pauses_and_preserves_shorter_ones() {
        let fps = Rational::new(30, 1).unwrap();
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: "dialogue.mp4".into(),
            name: "dialogue".to_owned(),
            duration: TimeCode(120),
            fps,
            kind: MediaKind::AudioVideo,
            resolution: Some((320, 180)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            assumed_from: None,
        };
        let transcript = AssetTranscript {
            asset: asset.id,
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            words: vec![
                TranscriptWord {
                    text: "First.".to_owned(),
                    source_start: TimeCode(5),
                    source_end: TimeCode(15),
                    speaker: None,
                },
                TranscriptWord {
                    text: "Um".to_owned(),
                    source_start: TimeCode(25),
                    source_end: TimeCode(30),
                    speaker: None,
                },
                TranscriptWord {
                    text: "uh,".to_owned(),
                    source_start: TimeCode(30),
                    source_end: TimeCode(35),
                    speaker: None,
                },
                TranscriptWord {
                    text: "Then".to_owned(),
                    source_start: TimeCode(50),
                    source_end: TimeCode(60),
                    speaker: None,
                },
            ],
        };
        let silences = AssetSilences {
            asset: asset.id,
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            source_frames: asset.duration,
            threshold_dbfs_hundredths: -4_000,
            window_milliseconds: 20,
            spans: vec![
                SilenceSpan {
                    source_start: TimeCode(15),
                    source_end: TimeCode(25),
                },
                SilenceSpan {
                    source_start: TimeCode(35),
                    source_end: TimeCode(50),
                },
            ],
        };

        let bridges =
            dialogue_filler_bridges(&transcript, &silences, Some(TimeCode(12)), TimeCode(20));
        assert_eq!(bridges.len(), 1);
        assert_eq!(bridges[0].cut_start, TimeCode(21));
        assert_eq!(bridges[0].cut_end, TimeCode(44));
        assert_eq!(bridges[0].retained_pause_source_frames, TimeCode(12));
        assert_eq!(bridges[0].measurement, "acoustic_silence");
        let preserved =
            dialogue_filler_bridges(&transcript, &silences, Some(TimeCode(30)), TimeCode(20));
        assert_eq!(preserved[0].available_pause_source_frames, TimeCode(25));
        assert_eq!(preserved[0].retained_pause_source_frames, TimeCode(25));
        assert_eq!(preserved[0].cut_start, TimeCode(25));
        assert_eq!(preserved[0].cut_end, TimeCode(35));
        assert_eq!(
            dialogue_keep_ranges(
                &asset,
                &transcript,
                &silences,
                TimeCode(5),
                true,
                DialoguePacingSettings {
                    retained_pause: TimeCode(6),
                    filler_padding: TimeCode(3),
                    maximum_filler_bridge_pause: Some(TimeCode(12)),
                },
                TimeCode::ZERO..asset.duration,
            ),
            vec![TimeCode(0)..TimeCode(19), TimeCode(46)..TimeCode(120)]
        );
    }

    #[test]
    fn dialogue_filler_bridge_uses_acoustic_edges_when_asr_endpoints_are_late() {
        let fps = Rational::new(30, 1).unwrap();
        let transcript = AssetTranscript {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            words: vec![
                TranscriptWord {
                    text: "rain".to_owned(),
                    source_start: TimeCode(128),
                    source_end: TimeCode(141),
                    speaker: None,
                },
                TranscriptWord {
                    text: "um".to_owned(),
                    source_start: TimeCode(162),
                    source_end: TimeCode(184),
                    speaker: None,
                },
                TranscriptWord {
                    text: "um".to_owned(),
                    source_start: TimeCode(197),
                    source_end: TimeCode(219),
                    speaker: None,
                },
                TranscriptWord {
                    text: "Neighbors".to_owned(),
                    source_start: TimeCode(233),
                    source_end: TimeCode(245),
                    speaker: None,
                },
            ],
        };
        let silences = AssetSilences {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            source_frames: TimeCode(331),
            threshold_dbfs_hundredths: -3_500,
            window_milliseconds: 10,
            spans: vec![
                SilenceSpan {
                    source_start: TimeCode(108),
                    source_end: TimeCode(162),
                },
                SilenceSpan {
                    source_start: TimeCode(205),
                    source_end: TimeCode(234),
                },
            ],
        };

        let bridges =
            dialogue_filler_bridges(&transcript, &silences, Some(TimeCode(12)), TimeCode(20));

        assert_eq!(bridges.len(), 1);
        assert_eq!(bridges[0].source_start, TimeCode(108));
        assert_eq!(bridges[0].source_end, TimeCode(234));
        assert_eq!(bridges[0].cut_start, TimeCode(114));
        assert_eq!(bridges[0].cut_end, TimeCode(228));
        assert_eq!(bridges[0].retained_pause_source_frames, TimeCode(12));
        assert_eq!(bridges[0].measurement, "acoustic_silence");
    }

    #[test]
    fn dialogue_filler_bridge_never_leaves_one_cuttable_acoustic_flank() {
        let fps = Rational::new(30, 1).unwrap();
        let transcript = AssetTranscript {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            words: vec![
                TranscriptWord {
                    text: "built".to_owned(),
                    source_start: TimeCode(96),
                    source_end: TimeCode(104),
                    speaker: None,
                },
                TranscriptWord {
                    text: "Um".to_owned(),
                    source_start: TimeCode(162),
                    source_end: TimeCode(193),
                    speaker: None,
                },
                TranscriptWord {
                    text: "Um".to_owned(),
                    source_start: TimeCode(193),
                    source_end: TimeCode(229),
                    speaker: None,
                },
                TranscriptWord {
                    text: "Then".to_owned(),
                    source_start: TimeCode(233),
                    source_end: TimeCode(237),
                    speaker: None,
                },
            ],
        };
        let silences = AssetSilences {
            asset: AssetId(1),
            content_sha256: "fixture".to_owned(),
            source_fps: fps,
            source_frames: TimeCode(323),
            threshold_dbfs_hundredths: -3_500,
            window_milliseconds: 10,
            spans: vec![
                SilenceSpan {
                    source_start: TimeCode(107),
                    source_end: TimeCode(162),
                },
                SilenceSpan {
                    source_start: TimeCode(205),
                    source_end: TimeCode(234),
                },
            ],
        };

        let bridges =
            dialogue_filler_bridges(&transcript, &silences, Some(TimeCode(31)), TimeCode(20));

        assert_eq!(bridges.len(), 1);
        assert_eq!(
            bridges[0].maximum_contiguous_pause_source_frames,
            TimeCode(19)
        );
        assert_eq!(bridges[0].retained_pause_source_frames, TimeCode(24));
        assert_eq!(bridges[0].cut_start, TimeCode(126));
        assert_eq!(bridges[0].cut_end, TimeCode(229));
    }

    #[test]
    fn caption_hold_is_clamped_to_the_media_timeline() {
        let mut cues = vec![CaptionCue {
            start: TimeCode(90),
            end: TimeCode(115),
            text: "last line".to_owned(),
        }];
        clamp_caption_cues_to_duration(&mut cues, TimeCode(100));
        assert_eq!(cues[0].end, TimeCode(100));
    }

    #[test]
    fn mixed_validity_edit_plan_rejects_without_partial_state() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(
            core.clone(),
            playback,
            analysis,
            ConfirmationBroker::default(),
        );
        let result = service
            .call_blocking(plan_request(json!([
                {"AddTrack": {"track": {"id": 2, "kind": "Video", "clips": []}}},
                {"AddTrack": {"track": {"id": 2, "kind": "Video", "clips": []}}}
            ])))
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let text = &result.content[0].as_text().unwrap().text;
        assert!(text.contains("op 1 add_track: rolled back"));
        assert!(text.contains("op 2 add_track: rejected"));
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected document");
        };
        assert!(document.tracks.iter().all(|track| track.id != TrackId(2)));
    }

    #[test]
    fn destructive_edit_plan_uses_one_summary_confirmation_for_approve_and_reject() {
        for approve in [true, false] {
            let (core, playback, analysis) = fixture();
            let broker = ConfirmationBroker::with_timeout(Duration::from_secs(1));
            let result = invoke_in_background(
                KinewrightMcp::new(core.clone(), playback, analysis, broker.clone()),
                plan_request(json!([
                    {"RemoveTrack": {"track": 1}}
                ])),
            );
            let request = wait_for_request(&broker);
            assert_eq!(request.tool_name, "apply_edit_plan");
            assert_eq!(
                request.description,
                "Plan removes 1 clip and 1 track - approve?"
            );
            if approve {
                assert!(broker.approve(request.id));
            } else {
                assert!(broker.reject(request.id, "keep the plan unchanged"));
            }
            let result = result
                .recv_timeout(Duration::from_secs(1))
                .unwrap()
                .unwrap();
            assert_eq!(result.is_error, Some(!approve));
            let Event::QueryResult(QueryResult::Document(document)) =
                core.request(Command::Query(Query::Document)).unwrap()
            else {
                panic!("expected document");
            };
            assert_eq!(document.tracks.is_empty(), approve);
        }
    }

    fn cc4_project_directory(label: &str) -> PathBuf {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "kinewright-cc4-{}-{label}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        path
    }

    /// A real, parseable `.cube` source: the pinned built-in bake, which round
    /// trips through the production parser by construction (CC4 §2.6).
    fn cc4_write_source_cube(directory: &Path) -> PathBuf {
        let path = directory.join("warm.cube");
        std::fs::write(&path, kinewright_media::BuiltinLook::Warm.canonical_text()).unwrap();
        path
    }

    fn cc4_service_with_project(
        broker: ConfirmationBroker,
        project_path: Option<PathBuf>,
    ) -> KinewrightMcp {
        let (core, playback, analysis) = fixture();
        KinewrightMcp::configured(
            core,
            playback,
            analysis,
            None,
            broker,
            true,
            Arc::new(RwLock::new(project_path)),
            Arc::new(RwLock::new(IncidentLog::default())),
        )
    }

    fn cc4_import_request(path: &Path) -> CallToolRequestParams {
        CallToolRequestParams::new("import_lut_asset").with_arguments(serde_json::Map::from_iter([
            ("expected_revision".to_owned(), serde_json::json!(0)),
            ("path".to_owned(), serde_json::json!(path)),
        ]))
    }

    fn cc4_document_of(service: &KinewrightMcp) -> Arc<Document> {
        let Event::QueryResult(QueryResult::Document(document)) = service
            .core
            .request(Command::Query(Query::Document))
            .unwrap()
        else {
            panic!("expected a document query result");
        };
        document
    }

    /// CC4 §8, §13: the confirmation is requested before the first byte is
    /// read, so a refused import leaves no store file and no document change.
    #[test]
    fn cc4_refused_import_writes_no_store_file_and_changes_no_document() {
        let directory = cc4_project_directory("import-refused");
        let source = cc4_write_source_cube(&directory);
        let project = directory.join("edit.kinewright");
        let store_root = directory.join("edit.kinewright-assets");
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(2));
        let service = cc4_service_with_project(broker.clone(), Some(project));

        let result = invoke_in_background(service.clone(), cc4_import_request(&source));
        let request = wait_for_request(&broker);
        assert_eq!(request.tool_name, "import_lut_asset");
        assert!(
            request.description.contains("edit.kinewright-assets"),
            "the operator is told exactly where the bytes would be written: {}",
            request.description
        );
        assert!(broker.reject(request.id, "rejected by user"));

        let result = result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "import_refused");
        assert_eq!(structured["details"]["store_file_written"], false);
        assert_eq!(structured["details"]["document_changed"], false);

        assert!(
            !store_root.exists(),
            "a refused import must not create the project LUT store"
        );
        let document = cc4_document_of(&service);
        assert!(document.lut_assets.is_empty());
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// CC4 §2.4: an approved import parses, hashes, stores, and registers the
    /// asset as one undoable `AddLutAsset`.
    #[test]
    fn cc4_approved_import_registers_the_hashed_asset() {
        let directory = cc4_project_directory("import-approved");
        let source = cc4_write_source_cube(&directory);
        let project = directory.join("edit.kinewright");
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(2));
        let service = cc4_service_with_project(broker.clone(), Some(project));

        let result = invoke_in_background(service.clone(), cc4_import_request(&source));
        let request = wait_for_request(&broker);
        assert!(broker.approve(request.id));
        let result = result
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{:?}", result.content);

        let expected_sha = kinewright_media::BuiltinLook::Warm.pinned_sha256();
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["lut_asset"]["lut_asset_id"], 1);
        assert_eq!(structured["lut_asset"]["sha256"], expected_sha);
        assert_eq!(structured["lut_asset"]["kind"], "cube_3d");
        assert_eq!(structured["applied"], true);

        let stored = directory
            .join("edit.kinewright-assets")
            .join("luts")
            .join(format!("{expected_sha}.cube"));
        assert!(
            stored.is_file(),
            "the hashed bytes land in the project store"
        );

        let document = cc4_document_of(&service);
        assert_eq!(document.lut_assets.len(), 1);
        assert_eq!(document.lut_assets[0].sha256, expected_sha);

        let listed = service.list_look_assets().unwrap();
        let listed = listed.structured_content.unwrap();
        assert_eq!(listed["store_root_known"], true);
        assert_eq!(listed["assets"][0]["availability"]["kind"], "verified");
        assert_eq!(listed["assets"][0]["referenced_by"], serde_json::json!([]));
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// CC4 §2.2: a project that has never been saved has no store root, and
    /// the refusal is typed rather than an invented temporary location.
    #[test]
    fn cc4_import_requires_a_saved_project() {
        let directory = cc4_project_directory("import-unsaved");
        let source = cc4_write_source_cube(&directory);
        let broker = ConfirmationBroker::with_timeout(Duration::from_millis(50));
        let service = cc4_service_with_project(broker, None);

        let result = service.call_blocking(cc4_import_request(&source)).unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "project_not_saved");
        assert_eq!(structured["details"]["field"], "project_path");
        assert!(
            structured["details"]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("Save the project")
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A service whose clip 1 carries exactly `effects`.
    fn cc4_legacy_service(
        effects: Vec<Effect>,
        broker: ConfirmationBroker,
        project_path: Option<PathBuf>,
    ) -> KinewrightMcp {
        let (seed_core, _, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed).clone();
        document.tracks[0].clips[0].effects = effects;
        document
            .validate()
            .expect("the seeded legacy stack is valid");
        let media = Arc::new(NoopMedia::default());
        KinewrightMcp::configured(
            Core::for_test(document).unwrap(),
            media.clone(),
            media,
            None,
            broker,
            true,
            Arc::new(RwLock::new(project_path)),
            Arc::new(RwLock::new(IncidentLog::default())),
        )
    }

    fn cc4_look_lut(id: u64, preset_token: i64, intensity_percent: i64) -> Effect {
        Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(id),
            name: "look_lut".to_owned(),
            parameters: BTreeMap::from([
                ("preset_token".to_owned(), ParamValue::Integer(preset_token)),
                (
                    "intensity_percent".to_owned(),
                    ParamValue::Integer(intensity_percent),
                ),
            ]),
            keyframes: BTreeMap::new(),
        }
    }

    fn cc4_convert_request(revision: u64, clip: u64, effect: u64) -> CallToolRequestParams {
        CallToolRequestParams::new("convert_legacy_look").with_arguments(
            serde_json::Map::from_iter([
                ("expected_revision".to_owned(), serde_json::json!(revision)),
                ("clip_id".to_owned(), serde_json::json!(clip)),
                ("effect_id".to_owned(), serde_json::json!(effect)),
            ]),
        )
    }

    /// CC4 §8, §9: the published `[AddLutAsset, ConvertLegacyLook]` batch is
    /// only `ready` because one tool can submit it. The built-in is registered
    /// exactly once; a second conversion of the same look reuses that record
    /// rather than allocating a duplicate id for identical bytes.
    #[test]
    fn cc4_convert_legacy_look_registers_the_builtin_once_and_reuses_the_record() {
        let service = cc4_legacy_service(
            vec![cc4_look_lut(5, 1, 50), cc4_look_lut(6, 1, 100)],
            ConfirmationBroker::default(),
            None,
        );

        // The evidence surface names the tool that can actually submit it.
        let context = service
            .call_blocking(CallToolRequestParams::new("get_color_context"))
            .unwrap();
        let context = context.structured_content.unwrap();
        let conversions = context["legacy_look_conversions"].as_array().unwrap();
        assert_eq!(conversions.len(), 2);
        assert_eq!(conversions[0]["status"], "ready");
        assert_eq!(conversions[0]["builtin_name"], "warm");
        assert_eq!(conversions[0]["mix_basis_points"], 5_000);
        assert!(
            conversions[0]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("convert_legacy_look"),
            "{}",
            conversions[0]
        );

        let first = service.call_blocking(cc4_convert_request(0, 1, 5)).unwrap();
        assert_eq!(first.is_error, Some(false), "{:?}", first.content);
        let first = first.structured_content.unwrap();
        assert_eq!(first["applied"], true);
        assert_eq!(first["bit_identical_to_legacy"], false);
        assert_eq!(first["conversion"]["source"], "builtin");
        assert_eq!(first["conversion"]["reused_existing_asset"], false);
        assert_eq!(first["conversion"]["store_file_written"], false);
        assert_eq!(first["conversion"]["mix_basis_points"], 5_000);
        assert_eq!(first["operations"].as_array().unwrap().len(), 2);
        // A built-in needs no store, so its availability is still verified.
        assert_eq!(first["lut_asset"]["availability"]["kind"], "verified");
        assert_eq!(
            first["lut_asset"]["recovery_action"],
            serde_json::Value::Null
        );

        let document = cc4_document_of(&service);
        assert_eq!(document.lut_assets.len(), 1);
        assert_eq!(
            document.lut_assets[0].sha256,
            kinewright_media::BuiltinLook::Warm.pinned_sha256()
        );
        let effects = &document.tracks[0].clips[0].effects;
        assert_eq!(effects[0].name, "creative_look");
        assert_eq!(effects[0].id, EffectId(5));
        assert_eq!(
            effects[0].parameters["mix_basis_points"],
            ParamValue::Integer(5_000)
        );
        assert_eq!(effects[1].name, "look_lut");

        let second = service.call_blocking(cc4_convert_request(1, 1, 6)).unwrap();
        assert_eq!(second.is_error, Some(false), "{:?}", second.content);
        let second = second.structured_content.unwrap();
        assert_eq!(second["conversion"]["reused_existing_asset"], true);
        assert_eq!(second["conversion"]["lut_asset_id"], 1);
        assert_eq!(
            second["operations"].as_array().unwrap().len(),
            1,
            "the registered record is reused, so no second AddLutAsset is emitted"
        );

        let document = cc4_document_of(&service);
        assert_eq!(
            document.lut_assets.len(),
            1,
            "identical bytes are one content-addressed asset"
        );
        assert!(
            document.tracks[0].clips[0]
                .effects
                .iter()
                .all(|effect| effect.name == "creative_look")
        );
    }

    /// CC4 §8: the conversion is revision-gated and fails closed.
    #[test]
    fn cc4_convert_legacy_look_fails_closed_on_a_stale_revision() {
        let service = cc4_legacy_service(
            vec![cc4_look_lut(5, 2, 100)],
            ConfirmationBroker::default(),
            None,
        );
        let stale = service.call_blocking(cc4_convert_request(9, 1, 5)).unwrap();
        assert_eq!(stale.is_error, Some(true));
        let stale = stale.structured_content.unwrap();
        assert_eq!(stale["code"], "revision_conflict");
        assert_eq!(stale["details"]["field"], "expected_revision");
        assert_eq!(stale["details"]["observed"], 9);
        assert_eq!(stale["details"]["allowed"], 0);
        assert_eq!(stale["applied"], false);

        let document = cc4_document_of(&service);
        assert!(document.lut_assets.is_empty());
        assert_eq!(document.tracks[0].clips[0].effects[0].name, "look_lut");
    }

    /// CC4 §8, §13: a `cube_lut` conversion imports through the same
    /// confirmation path as `import_lut_asset`, so a refusal leaves no store
    /// file and no document change.
    #[test]
    fn cc4_refused_legacy_cube_conversion_writes_nothing() {
        let directory = cc4_project_directory("convert-refused");
        let source = cc4_write_source_cube(&directory);
        let project = directory.join("edit.kinewright");
        let store_root = directory.join("edit.kinewright-assets");
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(2));
        let service = cc4_legacy_service(
            vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(5),
                name: "cube_lut".to_owned(),
                parameters: BTreeMap::from([(
                    "path".to_owned(),
                    ParamValue::Text(source.display().to_string()),
                )]),
                keyframes: BTreeMap::new(),
            }],
            broker.clone(),
            Some(project),
        );

        let result = invoke_in_background(service.clone(), cc4_convert_request(0, 1, 5));
        let request = wait_for_request(&broker);
        assert_eq!(request.tool_name, "convert_legacy_look");
        assert!(
            request.description.contains("edit.kinewright-assets"),
            "the operator is told exactly where the bytes would be written: {}",
            request.description
        );
        assert!(broker.reject(request.id, "rejected by user"));

        let result = result
            .recv_timeout(Duration::from_secs(2))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "import_refused");
        assert_eq!(structured["details"]["store_file_written"], false);
        assert_eq!(structured["details"]["document_changed"], false);

        assert!(
            !store_root.exists(),
            "a refused conversion must not create the project LUT store"
        );
        let document = cc4_document_of(&service);
        assert!(document.lut_assets.is_empty());
        assert_eq!(document.tracks[0].clips[0].effects[0].name, "cube_lut");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// CC4 §8: an approved `cube_lut` conversion imports the bytes and
    /// converts in one batch.
    #[test]
    fn cc4_approved_legacy_cube_conversion_imports_and_converts() {
        let directory = cc4_project_directory("convert-approved");
        let source = cc4_write_source_cube(&directory);
        let project = directory.join("edit.kinewright");
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(2));
        let service = cc4_legacy_service(
            vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(5),
                name: "cube_lut".to_owned(),
                parameters: BTreeMap::from([
                    (
                        "path".to_owned(),
                        ParamValue::Text(source.display().to_string()),
                    ),
                    ("intensity_percent".to_owned(), ParamValue::Integer(40)),
                ]),
                keyframes: BTreeMap::new(),
            }],
            broker.clone(),
            Some(project),
        );

        let result = invoke_in_background(service.clone(), cc4_convert_request(0, 1, 5));
        let request = wait_for_request(&broker);
        assert!(broker.approve(request.id));
        let result = result
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(result.is_error, Some(false), "{:?}", result.content);
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["conversion"]["source"], "imported");
        assert_eq!(structured["conversion"]["store_file_written"], true);
        assert_eq!(structured["conversion"]["mix_basis_points"], 4_000);
        assert_eq!(structured["lut_asset"]["availability"]["kind"], "verified");

        let expected_sha = kinewright_media::BuiltinLook::Warm.pinned_sha256();
        assert!(
            directory
                .join("edit.kinewright-assets")
                .join("luts")
                .join(format!("{expected_sha}.cube"))
                .is_file()
        );
        let document = cc4_document_of(&service);
        assert_eq!(document.lut_assets.len(), 1);
        assert_eq!(document.tracks[0].clips[0].effects[0].name, "creative_look");
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// CC4 §8: a node that cannot be converted carries the full typed
    /// rejection shape, not a bare message.
    ///
    /// The document-level `unconvertible` statuses (`invalid_preset_token`,
    /// `missing_external_lut_path`) are only reachable from a hand-edited
    /// project - Core rejects both at `validate` - so they are covered as a
    /// unit on `legacy_look_conversions_value` in `color_status`.
    #[test]
    fn cc4_unconvertible_legacy_look_reports_field_observed_and_allowed() {
        let service = cc4_legacy_service(
            vec![Effect {
                enabled: true,
                enabled_curve: None,
                id: EffectId(6),
                name: "primary_correction".to_owned(),
                parameters: BTreeMap::from([(
                    "exposure_milli_stops".to_owned(),
                    ParamValue::Integer(100),
                )]),
                keyframes: BTreeMap::new(),
            }],
            ConfirmationBroker::default(),
            None,
        );

        // A managed node is not a legacy look, and says so with its own shape.
        let refused = service.call_blocking(cc4_convert_request(0, 1, 6)).unwrap();
        assert_eq!(refused.is_error, Some(true));
        let refused = refused.structured_content.unwrap();
        assert_eq!(refused["code"], "not_a_legacy_look");
        assert_eq!(refused["details"]["field"], "effect_id");
        assert_eq!(refused["details"]["observed"], "primary_correction");
        assert_eq!(
            refused["details"]["allowed"],
            serde_json::json!(["look_lut", "cube_lut"])
        );
        assert!(refused["details"]["recovery_action"].is_string());
    }

    /// CC4 §2.1: importing the same bytes twice is the same asset, so the
    /// second import reuses the record instead of allocating a second id.
    #[test]
    fn cc4_import_lut_asset_reuses_a_record_with_the_same_content_hash() {
        let directory = cc4_project_directory("import-dedup");
        let source = cc4_write_source_cube(&directory);
        let copy = directory.join("warm-copy.cube");
        std::fs::copy(&source, &copy).unwrap();
        let project = directory.join("edit.kinewright");
        let broker = ConfirmationBroker::with_timeout(Duration::from_secs(2));
        let service = cc4_service_with_project(broker.clone(), Some(project));

        let first = invoke_in_background(service.clone(), cc4_import_request(&source));
        assert!(broker.approve(wait_for_request(&broker).id));
        let first = first.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();
        assert_eq!(first.is_error, Some(false));
        assert_eq!(
            first.structured_content.unwrap()["reused_existing_asset"],
            false
        );

        // A different path, the same bytes: still one asset.
        let request = CallToolRequestParams::new("import_lut_asset").with_arguments(
            serde_json::Map::from_iter([
                ("expected_revision".to_owned(), serde_json::json!(1)),
                ("path".to_owned(), serde_json::json!(copy)),
            ]),
        );
        let second = invoke_in_background(service.clone(), request);
        assert!(broker.approve(wait_for_request(&broker).id));
        let second = second
            .recv_timeout(Duration::from_secs(5))
            .unwrap()
            .unwrap();
        assert_eq!(second.is_error, Some(false), "{:?}", second.content);
        let second = second.structured_content.unwrap();
        assert_eq!(second["reused_existing_asset"], true);
        assert_eq!(second["applied"], false);
        assert_eq!(second["lut_asset"]["lut_asset_id"], 1);

        let document = cc4_document_of(&service);
        assert_eq!(document.lut_assets.len(), 1);
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// CC4 §8: every `import_lut_asset` rejection is structured, including the
    /// revision conflict.
    #[test]
    fn cc4_import_lut_asset_revision_conflict_is_structured() {
        let directory = cc4_project_directory("import-conflict");
        let source = cc4_write_source_cube(&directory);
        let project = directory.join("edit.kinewright");
        let broker = ConfirmationBroker::with_timeout(Duration::from_millis(50));
        let service = cc4_service_with_project(broker, Some(project));

        let request = CallToolRequestParams::new("import_lut_asset").with_arguments(
            serde_json::Map::from_iter([
                ("expected_revision".to_owned(), serde_json::json!(7)),
                ("path".to_owned(), serde_json::json!(source)),
            ]),
        );
        let result = service.call_blocking(request).unwrap();
        assert_eq!(result.is_error, Some(true));
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "revision_conflict");
        assert_eq!(structured["details"]["field"], "expected_revision");
        assert_eq!(structured["details"]["observed"], 7);
        assert_eq!(structured["details"]["allowed"], 0);
        assert!(
            structured["details"]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("get_timeline_state")
        );
        assert!(
            !directory.join("edit.kinewright-assets").exists(),
            "a conflict is detected before the store is touched"
        );
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// CC4 §2.3: a built-in is `verified` from this binary's own bake, so an
    /// unsaved project reports it honestly instead of `unknown_no_store`.
    /// Only an *imported* asset needs a store to resolve.
    #[test]
    fn cc4_builtin_availability_needs_no_store_root() {
        let (seed_core, _, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed).clone();
        let mut stale =
            kinewright_media::BuiltinLook::Cool.to_lut_asset(kinewright_core::LutAssetId(2));
        stale.sha256 = "0".repeat(64);
        document.lut_assets = vec![
            kinewright_media::BuiltinLook::Warm.to_lut_asset(kinewright_core::LutAssetId(1)),
            stale,
            LutAsset {
                id: kinewright_core::LutAssetId(3),
                sha256: "a".repeat(64),
                title: "Imported".to_owned(),
                kind: kinewright_core::LutAssetKind::Cube3d,
                size: 2,
                byte_len: 64,
                domain_min_millionths: [0; 3],
                domain_max_millionths: [1_000_000; 3],
                source: kinewright_core::LutAssetSource::Imported {
                    source_path: "vendor.cube".to_owned(),
                },
            },
        ];
        document
            .validate()
            .expect("the seeded asset table is valid");
        let media = Arc::new(NoopMedia::default());
        let service = KinewrightMcp::configured(
            Core::for_test(document).unwrap(),
            media.clone(),
            media,
            None,
            ConfirmationBroker::default(),
            true,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
        );

        let listed = service.list_look_assets().unwrap();
        let listed = listed.structured_content.unwrap();
        assert_eq!(listed["store_root_known"], false);
        assert_eq!(listed["assets"][0]["availability"]["kind"], "verified");
        assert_eq!(
            listed["assets"][0]["recovery_action"],
            serde_json::Value::Null
        );
        assert_eq!(listed["assets"][1]["availability"]["kind"], "changed");
        assert!(
            listed["assets"][1]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("sha256")
        );
        assert_eq!(
            listed["assets"][2]["availability"]["kind"], "unknown_no_store",
            "only imported bytes need a store to resolve"
        );
        assert!(
            listed["assets"][2]["recovery_action"]
                .as_str()
                .unwrap()
                .contains("Save the project")
        );
    }

    /// CC4 §8: the manifest asserts bypass identity, so a bypass variant that
    /// is not the byte-identical twin of the node-removed variant refuses the
    /// proof instead of publishing `bypass_matches_absent: false`.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn cc4_bypass_that_is_not_lossless_refuses_the_proof() {
        let (seed_core, _, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed).clone();
        document.media_pool[0].color_description = ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        };
        document.lut_assets =
            vec![kinewright_media::BuiltinLook::Warm.to_lut_asset(kinewright_core::LutAssetId(1))];
        document.tracks[0].clips[0].effects = vec![Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "creative_look".to_owned(),
            parameters: BTreeMap::from([("lut_asset_id".to_owned(), ParamValue::Integer(1))]),
            keyframes: BTreeMap::new(),
        }];
        document
            .validate()
            .expect("the CC4 stack is a valid document");
        let media = Arc::new(NoopMedia {
            bypass_leaks_pixel: Some(0x7f),
            ..NoopMedia::default()
        });
        let service = KinewrightMcp::new(
            Core::for_test(document).unwrap(),
            media.clone(),
            media,
            ConfirmationBroker::default(),
        );

        let refused = service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(1),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(9)),
                look_comparison: Some(LookComparison::Bypass),
                matte_comparison: None,
            })
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        let structured = refused.structured_content.unwrap();
        assert_eq!(structured["code"], "bypass_not_lossless");
        assert_eq!(structured["details"]["field"], "look_comparison");
        assert_eq!(structured["details"]["effect_id"], 9);
        let observed = &structured["details"]["observed"];
        assert_ne!(
            observed["absent_rgba8_pixels_sha256"],
            observed["bypass_rgba8_pixels_sha256"]
        );
        assert_eq!(observed["absent_raster"]["width"], 320);
        assert_eq!(observed["bypass_raster"]["height"], 180);
        assert!(structured["details"]["recovery_action"].is_string());

        // The same node compares cleanly when the two variants agree.
        let clean_media = Arc::new(NoopMedia::default());
        let (seed_core, _, _) = fixture();
        let Event::QueryResult(QueryResult::Document(seed)) =
            seed_core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut clean = (*seed).clone();
        clean.media_pool[0].color_description = document_color_description_for_managed_proof();
        clean.lut_assets =
            vec![kinewright_media::BuiltinLook::Warm.to_lut_asset(kinewright_core::LutAssetId(1))];
        clean.tracks[0].clips[0].effects = vec![Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "creative_look".to_owned(),
            parameters: BTreeMap::from([("lut_asset_id".to_owned(), ParamValue::Integer(1))]),
            keyframes: BTreeMap::new(),
        }];
        clean.validate().unwrap();
        let clean_service = KinewrightMcp::new(
            Core::for_test(clean).unwrap(),
            clean_media.clone(),
            clean_media,
            ConfirmationBroker::default(),
        );
        let proof = clean_service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(1),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(9)),
                look_comparison: Some(LookComparison::Bypass),
                matte_comparison: None,
            })
            .unwrap();
        assert_eq!(proof.is_error, Some(false), "{:?}", proof.content);
        assert_eq!(
            proof.structured_content.unwrap()["look_comparison"]["bypass_matches_absent"],
            true
        );
    }

    fn document_color_description_for_managed_proof() -> ColorDescription {
        ColorDescription {
            primaries: ColorPrimaries::Bt709,
            transfer: ColorTransfer::Bt709,
            matrix: ColorMatrix::Bt709,
            range: ColorRange::Limited,
            white_point: ColorWhitePoint::D65,
            bit_depth: ColorBitDepth::Eight,
            confidence_basis_points: 10_000,
            provenance: ColorProvenance::StreamMetadata,
        }
    }

    /// CC4 §8: the media LUT failure text is parsed with anchored field keys.
    ///
    /// A bare substring search matched `line` inside a path component such as
    /// `baseline`, and splitting on the first `"; "` truncated any value that
    /// contained one - both of which a real filesystem path can produce.
    ///
    /// Re-pointed at `MediaError::Store` by `IN1b` N4/CR-D1 and CR-D2: a
    /// `LutStoreError` and a `LutParseError` both cross the media boundary
    /// carrying the same
    /// `"<code>: <detail>; observed=<v>; allowed=<v>; line=<n>"` payload, and
    /// both now build `Store { code, message }` where they used to build
    /// `Backend(String)`. **The served body asserted below is byte for byte the
    /// one this test pinned at `b99c328`** — the anchored readers this test
    /// exists for are unchanged; only the input's wrapper moved. The two inputs
    /// here stay hand-built because this test is about the *readers*;
    /// `in1b_a_malformed_cube_serves_its_parse_code_through_the_typed_path`
    /// below drives the real parser and the real conversion.
    #[test]
    fn lut_error_fields_are_anchored_and_survive_semicolons_in_values() {
        let store = kinewright_core::MediaError::Store {
            code: "lut_store_root_invalid",
            message: "lut_store_root_invalid: the derived store root is not a directory; observed=/home/e/baseline; takes/edit.kinewright-assets; allowed=a writable directory".to_owned(),
        };
        let result = lut_store_error_result("import_lut_asset", &store);
        let structured = result.structured_content.unwrap();
        assert_eq!(structured["code"], "lut_store_root_invalid");
        assert_eq!(
            structured["message"],
            "the derived store root is not a directory"
        );
        assert_eq!(
            structured["details"]["observed"], "/home/e/baseline; takes/edit.kinewright-assets",
            "the value runs to the next anchored key, not to the first \"; \""
        );
        assert_eq!(structured["details"]["allowed"], "a writable directory");
        assert_eq!(
            structured["details"]["line"],
            serde_json::Value::Null,
            "`baseline` is not a `line` field"
        );

        let parse = kinewright_core::MediaError::Store {
            code: "invalid_lut_sample",
            message: "invalid_lut_sample: observed 1.0 2.0; allowed three floats in 0..=1; line 42"
                .to_owned(),
        };
        let structured = lut_store_error_result("import_lut_asset", &parse)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "invalid_lut_sample");
        assert_eq!(structured["details"]["observed"], "1.0 2.0");
        assert_eq!(structured["details"]["allowed"], "three floats in 0..=1");
        assert_eq!(structured["details"]["line"], "42");
    }

    /// `IN1b` §6.2 rule 4 and §9 clause 14: `lut_store_error_result` reads its
    /// code from [`kinewright_core::MediaError::recovery_code`], not from the
    /// rendered sentence.
    ///
    /// The discriminating input is a typed `MediaError` whose rendered text
    /// does **not** lead with its code: `SourceColor` renders
    /// *"managed source profile rejected: …"*, so the parser this replaces
    /// would have reported `managed source profile rejected` as the code. The
    /// second half drives `MediaError::Store`, which is what a real
    /// `LutStoreError` crosses as after `IN1b` N4/CR-D1, and asserts that the
    /// served body is byte for byte the one the hand-written parser produced.
    #[test]
    fn in1b_the_lut_store_result_reads_its_code_from_the_typed_error() {
        let typed = MediaError::SourceColor(ColorSourceError::UnknownPrimaries);
        assert_eq!(typed.recovery_code(), Some("unknown_source_primaries"));
        assert!(
            typed.to_string().starts_with("managed source profile"),
            "the rendered text must not lead with the code, or the test cannot discriminate"
        );
        let structured = lut_store_error_result("import_lut_asset", &typed)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "unknown_source_primaries");

        // A matte passthrough is typed after `IN1b` §3.9 rule 36 and carries no
        // `MediaError::Backend` label at all.
        let matte = MediaError::MatteProof(kinewright_core::MatteProofError::NoMatte);
        assert_eq!(matte.recovery_code(), Some("matte_proof_no_matte"));
        assert!(!matte.to_string().contains("media backend error: "));
        let structured = lut_store_error_result("import_lut_asset", &matte)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "matte_proof_no_matte");
        assert_eq!(structured["message"], "colour node carries no matte");

        // N4/CR-D1: `LutStoreError`'s eleven codes now arrive typed, and the
        // served shape is unchanged from the hand-parsed one.
        let store = MediaError::Store {
            code: "lut_store_root_invalid",
            message: "lut_store_root_invalid: the derived store root is not a directory; observed=/tmp/x; allowed=a writable directory"
                .to_owned(),
        };
        assert_eq!(store.recovery_code(), Some("lut_store_root_invalid"));
        assert!(
            store.to_string().starts_with("lut_store_root_invalid: "),
            "Store renders the bare payload, with no label, so no pinned text moves"
        );
        let structured = lut_store_error_result("import_lut_asset", &store)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "lut_store_root_invalid");
        assert_eq!(
            structured["message"],
            "the derived store root is not a directory"
        );
        assert_eq!(structured["details"]["observed"], "/tmp/x");
    }

    /// Erratum `IN1b`-D-R67, half a: the **only** remaining path to the tool
    /// label is a `MediaError` that declares no code at all.
    ///
    /// After N4/CR-D1 and CR-D2 every LUT family reaching this function is
    /// typed — `LutStoreError` and `LutParseError` both build
    /// `MediaError::Store { code, message }` — so `media_refusal_code`'s
    /// `fallback` argument is reached only by `MediaError::Backend`, and by the
    /// four other codeless variants (`NotImplemented`, `Cancelled` and the two
    /// mix-range refusals) which no LUT entry point returns. This test pins
    /// what that last case serves: the tool's own label, and the whole
    /// rendering under `details.message` so nothing is lost.
    ///
    /// The input is hand-built on purpose — it is the *shape* being pinned, not
    /// a producer — which is exactly why the second half of D-R67 needs the
    /// production-path test below instead of this one.
    #[test]
    fn in1b_a_codeless_backend_refusal_is_served_under_the_tool_label() {
        let bare =
            MediaError::Backend("the store root vanished while the import was running".to_owned());
        assert_eq!(bare.recovery_code(), None);
        let structured = lut_store_error_result("import_lut_asset", &bare)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "lut_import_failed");
        assert_eq!(
            structured["message"], "the store root vanished while the import was running",
            "a codeless refusal keeps its whole sentence as the detail"
        );
        assert_eq!(structured["details"]["observed"], serde_json::Value::Null);
        assert_eq!(structured["details"]["allowed"], serde_json::Value::Null);
        assert_eq!(structured["details"]["line"], serde_json::Value::Null);
        assert_eq!(
            structured["details"]["message"],
            bare.to_string(),
            "nothing is lost: the whole rendered sentence still reaches the caller"
        );
    }

    /// Erratum `IN1b`-D-R67, half b, and core request **CR-D2, landed**: a
    /// malformed `.cube` serves its own parse code again, through the
    /// production conversion.
    ///
    /// **This test exists because the pin it replaces could not fail.** D-R67's
    /// original pin hand-built a `MediaError::Backend(…)` and asserted the
    /// tool-label shape; when CR-D2 changed *who constructs the `MediaError`*
    /// — `impl From<LutParseError> for MediaError`
    /// (`kinewright-media/src/lut.rs:132`) now builds
    /// `Store { code, message }` — the hand-built value was unaffected and the
    /// pin stayed green through a served-text change in both directions. A pin
    /// over a value the production path does not construct cannot detect a
    /// change in its constructor, which is the lesson worth keeping.
    ///
    /// So this one starts from a genuinely malformed `.cube` source, runs it
    /// through the media crate's real parser, converts it with
    /// `MediaError::from` — the same conversion `LutStore::import_lut_asset`'s
    /// `?` performs on the file it is importing — and serves it through the
    /// production `lut_store_error_result`. **Measured, by temporarily reverting
    /// the conversion to `MediaError::Backend(parse.to_string())`:** the
    /// `recovery_code()` assertion fails `None` against
    /// `Some("unsupported_lut_format")`, and with that assertion removed the
    /// **served** one still fails, `"lut_import_failed"` against
    /// `"unsupported_lut_format"`. The test discriminates on the wire, not only
    /// on the type.
    ///
    /// `ColorPipelineError` is deliberately not part of this: erratum
    /// `IN1b`-A-R14's deferred half records that it has no code accessor, no
    /// `From` impl onto `MediaError` and no served result on this surface, so
    /// there is nothing here for it to regress.
    #[test]
    fn in1b_a_malformed_cube_serves_its_parse_code_through_the_typed_path() {
        // A 1D LUT: a real `.cube` header this build does not evaluate.
        let parse = kinewright_media::parse_cube_lut_typed("LUT_1D_SIZE 2\n0 0 0\n1 1 1\n")
            .expect_err("a 1D .cube is refused with a typed code");
        assert_eq!(parse.code.as_str(), "unsupported_lut_format");

        let error = kinewright_core::MediaError::from(parse);
        assert_eq!(
            error.recovery_code(),
            Some("unsupported_lut_format"),
            "CR-D2: the parse code crosses the media boundary as data"
        );
        assert!(
            error.to_string().starts_with("unsupported_lut_format: "),
            "Store renders the bare payload, with no label, so no pinned text moves: {error}"
        );

        let structured = lut_store_error_result("import_lut_asset", &error)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "unsupported_lut_format");
        assert_eq!(
            structured["message"],
            "observed=LUT_1D_SIZE 2; allowed=a 3D .cube LUT declared with LUT_3D_SIZE; line=1",
            "the detail is the rendering with the code prefix removed, byte for byte what the \
             hand-written parser produced at `b99c328`"
        );
        assert!(
            !structured["message"]
                .as_str()
                .unwrap()
                .contains("unsupported_lut_format"),
            "the code is served once, under `code`, and not left in the detail"
        );
        assert_eq!(structured["details"]["observed"], "LUT_1D_SIZE 2");
        assert_eq!(
            structured["details"]["allowed"],
            "a 3D .cube LUT declared with LUT_3D_SIZE"
        );
        assert_eq!(structured["details"]["line"], "1");
        assert_eq!(structured["details"]["field"], "path");
        assert_eq!(structured["details"]["message"], error.to_string());
    }

    /// `IN1b` §6.2 rule 4 and §7 item 31: the same for
    /// `room_tone_store_error_result`, **the parser that had no test at all**
    /// at `d4ed8eb`.
    #[test]
    fn in1b_the_room_tone_result_reads_its_code_from_the_typed_error() {
        let typed = MediaError::SourceColor(ColorSourceError::UnknownTransfer);
        assert_eq!(typed.recovery_code(), Some("unknown_source_transfer"));
        let structured = room_tone_store_error_result(&typed)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "unknown_source_transfer");
        // `field` and `recovery_action` are `capture_room_tone`'s tool-level
        // envelope, not the code's: they are hard-coded for the ten room-tone
        // refusals this path carries, so a typed non-store `MediaError` like
        // this one is served a field that is not its own. Asserted to record
        // the pairing, not to bless it — see the function's doc comment.
        assert_eq!(structured["details"]["field"], "source_end_frame");

        // N4/CR-D1: `RoomToneStoreError`'s ten codes arrive typed, with the
        // same `"<code>: <detail>; observed=…; allowed=…"` spelling
        // `LutStoreError` uses, and the same served body as before.
        let store = MediaError::Store {
            code: "room_tone_capture_malformed",
            message: "room_tone_capture_malformed: the capture is shorter than 500 ms; observed=120 ms; allowed=500 ms to 60 s"
                .to_owned(),
        };
        assert_eq!(store.recovery_code(), Some("room_tone_capture_malformed"));
        let structured = room_tone_store_error_result(&store)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "room_tone_capture_malformed");
        assert_eq!(structured["message"], "the capture is shorter than 500 ms");
        assert_eq!(structured["details"]["observed"], "120 ms");
        assert_eq!(structured["details"]["allowed"], "500 ms to 60 s");
        assert_eq!(
            structured["details"]["message"],
            store.to_string(),
            "the whole rendered sentence still reaches the caller"
        );

        // An unlabelled failure with no code at all falls back to the tool's
        // own code rather than reporting a fragment of a sentence.
        let bare = MediaError::Backend("the device disappeared".to_owned());
        let structured = room_tone_store_error_result(&bare)
            .structured_content
            .unwrap();
        assert_eq!(structured["code"], "room_tone_capture_failed");
    }

    /// CC4 §8: a *value* that begins with another field's key is still a
    /// value.
    ///
    /// The anchor at offset 0 exists for the rendered remainder, which really
    /// can lead with a key. Applying it while scanning inside an extracted
    /// value made `observed=allowed=x` and `observed line 1 2 3 4` terminate
    /// immediately and report the empty string.
    ///
    /// Re-pointed at `MediaError::Store` by `IN1b` N4/CR-D1 for the same reason
    /// `lut_error_fields_are_anchored_and_survive_semicolons_in_values` is, and
    /// with the same served body it asserted at `b99c328`.
    #[test]
    fn a_lut_error_value_that_begins_with_another_key_is_not_truncated() {
        let parse = kinewright_core::MediaError::Store {
            code: "invalid_lut_sample",
            message:
                "invalid_lut_sample: observed line 1 2 3 4; allowed three floats in 0..=1; line 12"
                    .to_owned(),
        };
        let structured = lut_store_error_result("import_lut_asset", &parse)
            .structured_content
            .unwrap();
        assert_eq!(structured["details"]["observed"], "line 1 2 3 4");
        assert_eq!(structured["details"]["allowed"], "three floats in 0..=1");
        assert_eq!(structured["details"]["line"], "12");

        let store = kinewright_core::MediaError::Store {
            code: "lut_store_root_invalid",
            message: "lut_store_root_invalid: the derived store root is a symbolic link; observed=allowed=x; allowed=a writable directory; line=3"
                .to_owned(),
        };
        let structured = lut_store_error_result("import_lut_asset", &store)
            .structured_content
            .unwrap();
        assert_eq!(
            structured["message"],
            "the derived store root is a symbolic link"
        );
        assert_eq!(structured["details"]["observed"], "allowed=x");
        assert_eq!(structured["details"]["allowed"], "a writable directory");
        assert_eq!(structured["details"]["line"], "3");
    }

    /// The anchor rules in isolation, so the two callers cannot drift apart.
    #[test]
    fn lut_error_field_anchors_only_at_a_field_boundary() {
        assert_eq!(
            lut_error_field_start("observed=x", "observed", true),
            Some(0)
        );
        assert_eq!(lut_error_field_start("observed=x", "observed", false), None);
        assert_eq!(
            lut_error_field_start("a; observed=x", "observed", false),
            Some(3)
        );
        // `baseline` is not a `line` field, at either anchor.
        assert_eq!(lut_error_field_start("baseline=x", "line", true), None);
        assert_eq!(lut_error_field_start("a; baseline=x", "line", false), None);
        // A leading detail sentence survives a value that starts with a key.
        assert_eq!(
            lut_error_detail("observed line 1 2 3 4; allowed three; line 12"),
            "observed line 1 2 3 4; allowed three; line 12",
            "a remainder that leads with a key has no detail sentence of its own"
        );
    }

    /// CC4 §8: `AddLutAsset` is blocked in all four places, exactly as
    /// `RelinkAsset` is, because only `import_lut_asset` can write the store.
    #[test]
    fn cc4_add_lut_asset_is_never_reachable_through_a_plan_or_generated_tool() {
        assert!(
            !operation_tools()
                .unwrap()
                .iter()
                .any(|definition| definition.tool.name == "add_lut_asset"),
            "the generated add_lut_asset operation tool must not exist"
        );
        assert!(crate::schema::UNGENERATED_OPERATION_VARIANTS.contains(&"AddLutAsset"));

        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let asset =
            kinewright_media::BuiltinLook::Warm.to_lut_asset(kinewright_core::LutAssetId(1));
        let operations = vec![Operation::AddLutAsset {
            asset: asset.clone(),
        }];

        let applied = service
            .apply_edit_plan(TimelineRevision(0), &operations)
            .unwrap();
        assert_eq!(applied.is_error, Some(true));
        assert!(
            applied.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("import_lut_asset")
        );

        let (revision, document) = service.snapshot().unwrap();
        let prepared = PreparedPlanStore::default()
            .prepare_operations(revision, revision, &document, operations);
        let error = prepared.expect_err("a prepared plan cannot register a LUT asset");
        assert!(error.to_string().contains("import_lut_asset"), "{error}");

        let dispatched = service
            .call_blocking(CallToolRequestParams::new("add_lut_asset").with_arguments(
                serde_json::Map::from_iter([(
                    "expected_revision".to_owned(),
                    serde_json::json!(0),
                )]),
            ))
            .unwrap();
        assert_eq!(dispatched.is_error, Some(true));
        assert!(
            dispatched.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("import_lut_asset")
        );
        assert!(document.lut_assets.is_empty());
    }

    /// CC4 §8 / M36: the two LUT descriptors never enumerate the `2^53` asset
    /// id range, and both planner tools stay well under a kilobyte.
    #[test]
    fn cc4_lut_tool_descriptors_stay_compact() {
        for kind in [ColorNodeKind::TechnicalLut, ColorNodeKind::CreativeLook] {
            let summary = lut_node_parameter_summary(kind);
            assert!(
                summary.len() < 1_024,
                "{} summary is {} bytes",
                kind.effect_name(),
                summary.len()
            );
            assert!(summary.contains("see list_look_assets"));
            assert!(!summary.contains("9007199254740991"));
            assert!(summary.contains("0 display709, 1 linear, 2 grade709"));
        }
        let registry = KinewrightMcp::capability_tools().unwrap();
        for name in ["plan_technical_lut", "plan_creative_look"] {
            let tool = registry
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("{name} must be an internal capability"));
            let description = tool.description.as_deref().unwrap_or_default();
            assert!(
                description.len() < 1_024,
                "{name} description is {} bytes",
                description.len()
            );
            assert!(!description.contains("9007199254740991"));
            assert_eq!(
                tool.annotations.as_ref().unwrap().read_only_hint,
                Some(true)
            );
        }
        let add_effect = operation_tools()
            .unwrap()
            .into_iter()
            .find(|definition| definition.tool.name == "add_effect")
            .unwrap();
        let description = add_effect.tool.description.as_deref().unwrap_or_default();
        assert!(description.contains("lut_asset_id (project LUT asset id; see list_look_assets"));
        assert!(!description.contains("9007199254740991"));
    }

    /// CC4 §8, §9: the CC4 tools join the internal registry as read-only
    /// planners/inspectors plus two confirmed destructive actions, and none of
    /// them reaches the seven-tool served surface.
    #[test]
    fn cc4_agent_surface_registers_the_look_capabilities() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let served = KinewrightMcp::served_tools().unwrap();
        let catalog = capabilities(&registry);
        for (name, kind) in [
            ("plan_technical_lut", CapabilityKind::Planner),
            ("plan_creative_look", CapabilityKind::Planner),
            ("list_look_assets", CapabilityKind::Inspector),
            ("import_lut_asset", CapabilityKind::Action),
            ("convert_legacy_look", CapabilityKind::Action),
        ] {
            assert!(
                registry.iter().any(|tool| tool.name == name),
                "{name} must be an internal capability"
            );
            assert!(
                !served.iter().any(|tool| tool.name == name),
                "{name} must stay off the served surface"
            );
            let descriptor = catalog
                .iter()
                .find(|descriptor| descriptor.name == name)
                .unwrap_or_else(|| panic!("{name} must appear in the capability directory"));
            assert_eq!(descriptor.kind, kind);
        }
        for name in ["import_lut_asset", "convert_legacy_look"] {
            let action = registry.iter().find(|tool| tool.name == name).unwrap();
            let annotations = action.annotations.as_ref().unwrap();
            assert_eq!(annotations.read_only_hint, Some(false), "{name}");
            assert_eq!(annotations.destructive_hint, Some(true), "{name}");
        }
        assert_eq!(
            registry
                .iter()
                .filter(|tool| tool.name == "convert_legacy_look")
                .count(),
            1,
            "the hand-written capability must replace the generated operation tool, not duplicate its name"
        );
        assert!(
            crate::runtime::is_invocable_capability("convert_legacy_look"),
            "conversion must be reachable through the compact dispatcher"
        );
    }

    /// CC4 §8: `render_color_proof` refuses the argument combinations it
    /// cannot answer honestly, and a LUT node is *not* one of them: it is
    /// carried all the way to the renderer, which fails on its own terms when
    /// it has no lattice.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn cc4_render_color_proof_validates_look_arguments_and_renders_lut_nodes() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());

        let conflict = service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(1),
                profile_assumption: None,
                parameters: BTreeMap::from([("exposure_milli_stops".to_owned(), 100)]),
                effect_id: Some(EffectId(1)),
                look_comparison: None,
                matte_comparison: None,
            })
            .unwrap();
        assert_eq!(conflict.is_error, Some(true));
        assert_eq!(
            conflict.structured_content.unwrap()["code"],
            "look_proof_parameters_conflict"
        );

        let orphan = service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(1),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: None,
                look_comparison: Some(LookComparison::Bypass),
                matte_comparison: None,
            })
            .unwrap();
        assert_eq!(orphan.is_error, Some(true));
        assert_eq!(
            orphan.structured_content.unwrap()["code"],
            "look_comparison_requires_effect_id"
        );

        let (_, seeded) = service.snapshot().unwrap();
        let mut with_primary = (*seeded).clone();
        with_primary.tracks[0].clips[0].effects = vec![Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(4),
            name: "primary_correction".to_owned(),
            parameters: BTreeMap::from([(
                "exposure_milli_stops".to_owned(),
                ParamValue::Integer(250),
            )]),
            keyframes: BTreeMap::new(),
        }];
        with_primary.validate().unwrap();
        let primary_service = KinewrightMcp::new(
            Core::for_test(with_primary).unwrap(),
            Arc::new(NoopMedia::default()),
            Arc::new(NoopMedia::default()),
            ConfirmationBroker::default(),
        );
        let unsupported = primary_service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(1),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(4)),
                look_comparison: Some(LookComparison::Bypass),
                matte_comparison: None,
            })
            .unwrap();
        assert_eq!(unsupported.is_error, Some(true));
        let structured = unsupported.structured_content.unwrap();
        assert_eq!(structured["code"], "bypass_unsupported_for_node");
        assert_eq!(
            structured["details"]["allowed"],
            serde_json::json!(["before", "after"])
        );

        // A LUT node reaches the renderer like any other managed node.
        let (_, document) = service.snapshot().unwrap();
        let mut with_look = (*document).clone();
        with_look.lut_assets =
            vec![kinewright_media::BuiltinLook::Warm.to_lut_asset(kinewright_core::LutAssetId(1))];
        with_look.tracks[0].clips[0].effects = vec![Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(9),
            name: "creative_look".to_owned(),
            parameters: BTreeMap::from([("lut_asset_id".to_owned(), ParamValue::Integer(1))]),
            keyframes: BTreeMap::new(),
        }];
        with_look
            .validate()
            .expect("the CC4 stack is a valid document");
        let look_service = KinewrightMcp::new(
            Core::for_test(with_look).unwrap(),
            Arc::new(NoopMedia::default()),
            Arc::new(NoopMedia::default()),
            ConfirmationBroker::default(),
        );
        let refused = look_service
            .render_color_proof(&RenderColorProofArgs {
                expected_revision: TimelineRevision(0),
                clip_id: ClipId(1),
                timecode: TimeCode(1),
                profile_assumption: None,
                parameters: BTreeMap::new(),
                effect_id: Some(EffectId(9)),
                look_comparison: Some(LookComparison::Bypass),
                matte_comparison: None,
            })
            .unwrap();
        assert_eq!(refused.is_error, Some(true));
        let structured = refused.structured_content.unwrap();
        assert_eq!(
            structured["code"], "needs_color_override",
            "the fixture's default source description is what stops this proof, \
             not the LUT node: {structured}"
        );
    }

    /// AU3 §6.3/B11: a document with two audio tracks, an existing bus, and a
    /// master chain — the three id spaces `first_effect_id` has to see.
    fn au3_normalization_document() -> Document {
        let Event::QueryResult(QueryResult::Document(seed)) = fixture()
            .0
            .request(Command::Query(Query::Document))
            .unwrap()
        else {
            panic!("expected fixture document");
        };
        let mut document = (*seed).clone();
        for (index, id) in [TrackId(2), TrackId(3)].into_iter().enumerate() {
            document.tracks.push(Track {
                id,
                kind: TrackKind::Audio,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(100 + u64::try_from(index).unwrap()),
                    asset: AssetId(1),
                    source_range: TimeCode::ZERO..TimeCode(60),
                    content: kinewright_core::ClipContent::Media,
                    timeline_start: TimeCode::ZERO,
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                }],
            });
        }
        document
    }

    fn au3_plan_args(track_ids: Vec<TrackId>) -> AudioNormalizationPlanArgs {
        AudioNormalizationPlanArgs {
            track_ids,
            target_lufs_hundredths: -1_600,
            maximum_sample_peak_dbfs_hundredths: -100,
            tolerance_hundredths: 100,
        }
    }

    /// AU3 §6.3/B11: every malformed argument `normalization_context` refuses,
    /// with its exact text.
    ///
    /// The planner is a `read_only` tool whose only output on a bad argument is
    /// this string, so the strings are the contract. They were previously
    /// pinned by nothing at all.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn normalization_context_refuses_each_malformed_argument() {
        let mut document = au3_normalization_document();
        for (args, expected) in [
            (
                au3_plan_args(Vec::new()),
                "track_ids must contain at least one audio source track",
            ),
            (
                au3_plan_args(vec![TrackId(2), TrackId(2)]),
                "track_ids must not contain duplicates",
            ),
            (au3_plan_args(vec![TrackId(77)]), "track 77 does not exist"),
            (
                AudioNormalizationPlanArgs {
                    target_lufs_hundredths: -2_401,
                    ..au3_plan_args(vec![TrackId(2)])
                },
                "target_lufs_hundredths must be in -2400..=-900",
            ),
            (
                AudioNormalizationPlanArgs {
                    maximum_sample_peak_dbfs_hundredths: 1,
                    ..au3_plan_args(vec![TrackId(2)])
                },
                "maximum_sample_peak_dbfs_hundredths must be in -300..=0",
            ),
            (
                AudioNormalizationPlanArgs {
                    tolerance_hundredths: 24,
                    ..au3_plan_args(vec![TrackId(2)])
                },
                "tolerance_hundredths must be in 25..=300",
            ),
        ] {
            assert_eq!(
                normalization_context(&document, &args).unwrap_err(),
                expected
            );
        }

        document.tracks.push(Track {
            id: TrackId(4),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: Vec::new(),
        });
        assert_eq!(
            normalization_context(&document, &au3_plan_args(vec![TrackId(4)])).unwrap_err(),
            "track 4 contains no audio source clips"
        );

        document.audio_mix.buses.push(kinewright_core::AudioBus {
            id: kinewright_core::AudioBusId(7),
            name: "Dialogue".to_owned(),
            tracks: vec![TrackId(3)],
            gain_tenth_db: 0,
            effects: Vec::new(),
            ducking_sidechain_tracks: Vec::new(),
            gain_curve: None,
        });
        assert_eq!(
            normalization_context(&document, &au3_plan_args(vec![TrackId(3)])).unwrap_err(),
            "track selection already intersects audio bus 7 (Dialogue); remove or deliberately \
             revise that mix before normalizing"
        );

        // AU5 §5.7 rule 111 / B11: the relaxation is narrow, and these are the arms that say how narrow.
        let repair_prefix = || {
            vec![
                static_audio_effect(
                    EffectId(11),
                    "audio_denoise",
                    &[("reduction_tenth_db", 120)],
                ),
                static_audio_effect(
                    EffectId(12),
                    "audio_declick",
                    &[("max_click_milliseconds", 1)],
                ),
            ]
        };
        let bus = document.audio_mix.buses.last_mut().unwrap();
        bus.effects = repair_prefix();
        bus.effects.push(static_audio_effect(
            EffectId(13),
            "audio_gain",
            &[("gain_tenth_db", -20)],
        ));
        assert_eq!(
            normalization_context(&document, &au3_plan_args(vec![TrackId(3)])).unwrap_err(),
            "track selection already intersects audio bus 7 (Dialogue); remove or deliberately \
             revise that mix before normalizing",
            "one non-repair node is enough to keep the refusal"
        );

        let bus = document.audio_mix.buses.last_mut().unwrap();
        bus.effects = repair_prefix();
        bus.tracks = vec![TrackId(2), TrackId(3)];
        assert_eq!(
            normalization_context(&document, &au3_plan_args(vec![TrackId(3)])).unwrap_err(),
            "track selection already intersects audio bus 7 (Dialogue); remove or deliberately \
             revise that mix before normalizing",
            "the tracks-equality condition is not optional"
        );

        let bus = document.audio_mix.buses.last_mut().unwrap();
        bus.tracks = vec![TrackId(3)];
        bus.gain_tenth_db = -35;
        bus.ducking_sidechain_tracks = vec![TrackId(2)];
        let context = normalization_context(&document, &au3_plan_args(vec![TrackId(3)])).unwrap();
        assert_eq!(context.bus_id, kinewright_core::AudioBusId(7));
        let extends = context.extends.as_ref().expect("bus 7 is extended");
        assert_eq!(extends.name, "Dialogue");
        assert_eq!(extends.tracks, vec![TrackId(3)]);
        assert_eq!(extends.gain_tenth_db, -35);
        assert_eq!(extends.ducking_sidechain_tracks, vec![TrackId(2)]);
        assert_eq!(
            extends
                .prefix
                .iter()
                .map(|effect| effect.name.as_str())
                .collect::<Vec<_>>(),
            vec!["audio_denoise", "audio_declick"]
        );
        let extended = normalization_bus(
            context.bus_id,
            context.first_effect_id,
            context.tracks.clone(),
            -900,
            -150,
            -300,
            context.extends.as_ref(),
        )
        .unwrap();
        assert_eq!(
            extended
                .effects
                .iter()
                .map(|effect| effect.name.as_str())
                .collect::<Vec<_>>(),
            vec![
                "audio_denoise",
                "audio_declick",
                "audio_gain",
                "audio_true_peak_limiter"
            ]
        );
        assert_eq!(extended.name, "Dialogue", "the bus keeps its own name");
        assert_eq!(extended.gain_tenth_db, -35, "the fader is not reset");
        assert_eq!(extended.ducking_sidechain_tracks, vec![TrackId(2)]);
        assert_eq!(
            context.first_effect_id, 13,
            "the appended ids start one past the prefix's own highest id"
        );
    }

    /// AU3 §6.3/B11: the plan's limiter is the inter-sample-aware one, in every
    /// branch, and it declares 5 ms of the 20 ms chain lookahead budget.
    ///
    /// The legacy `audio_limiter` clamps sample peaks only, so a chain that
    /// satisfied it could still overshoot the target's true-peak ceiling after
    /// a lossy encode — the exact failure this plan exists to prevent. The
    /// test asserts the node name is nowhere in any branch, not merely that
    /// the new one is present.
    #[test]
    fn normalization_bus_emits_a_true_peak_limiter_and_never_the_legacy_clamp() {
        for (label, gain, peak, expected_names) in [
            (
                "positive, no compression needed",
                600,
                -1_500,
                vec!["audio_compressor", "audio_true_peak_limiter"],
            ),
            (
                "positive, compression needed",
                2_800,
                -200,
                vec!["audio_compressor", "audio_gain", "audio_true_peak_limiter"],
            ),
            (
                "negative",
                -900,
                -150,
                vec!["audio_gain", "audio_true_peak_limiter"],
            ),
        ] {
            let bus = normalization_bus(
                kinewright_core::AudioBusId(3),
                42,
                vec![TrackId(2)],
                gain,
                peak,
                -300,
                None,
            )
            .unwrap();
            let names = bus
                .effects
                .iter()
                .map(|effect| effect.name.as_str())
                .collect::<Vec<_>>();
            assert_eq!(names, expected_names, "{label}");
            assert!(
                !names.contains(&"audio_limiter"),
                "{label}: the legacy sample-peak clamp must not be planned"
            );
            // Ids are allocated from `first_effect_id` upward, in chain order.
            assert_eq!(
                bus.effects
                    .iter()
                    .map(|effect| effect.id.0)
                    .collect::<Vec<_>>(),
                (42..42 + u64::try_from(names.len()).unwrap()).collect::<Vec<_>>(),
                "{label}"
            );

            let limiter = bus.effects.last().unwrap();
            for (parameter, value) in [
                ("ceiling_tenth_db", -30),
                ("lookahead_milliseconds", 5),
                ("release_milliseconds", 50),
                ("true_peak", 1),
            ] {
                assert_eq!(
                    limiter.static_integer_parameter(parameter),
                    Some(value),
                    "{label}: {parameter}"
                );
            }
            assert_eq!(
                kinewright_core::chain_lookahead_milliseconds(&bus.effects),
                5,
                "{label}"
            );
            assert_eq!(bus.gain_tenth_db, 0, "{label}");
            assert_eq!(bus.name, "Delivery normalization", "{label}");
        }
    }

    /// AU3 §6.3/B11: `first_effect_id` sees the master chain too.
    ///
    /// Effect ids are unique per owner (AU2 N1), so a master id could never
    /// have collided with a bus id; scanning it is symmetry, not a fix. What
    /// the test pins is that the one place allocating audio effect ids reads
    /// every audio effect the document has, so the plan's ids never repeat a
    /// number a reader can already see on screen.
    #[test]
    fn first_effect_id_scans_the_master_chain() {
        let mut document = au3_normalization_document();
        let baseline = normalization_context(&document, &au3_plan_args(vec![TrackId(2)]))
            .unwrap()
            .first_effect_id;
        assert_eq!(baseline, 1, "an untouched fixture allocates from 1");

        document.audio_mix.master.effects.push(static_audio_effect(
            EffectId(31),
            "audio_gain",
            &[("gain_tenth_db", -20)],
        ));
        assert_eq!(
            normalization_context(&document, &au3_plan_args(vec![TrackId(2)]))
                .unwrap()
                .first_effect_id,
            32,
            "the master chain's highest id is one the plan must not reuse"
        );
    }

    /// AU3 §6.3/B11 and §6.4/B10: the three rewritten Part B descriptions say
    /// what changed under them.
    ///
    /// The planner's re-cue clause (F17b) is the one an agent needs before it
    /// commits: a bus that declares lookahead stops and re-cues a running
    /// playback, and a caller that does not know that reads the gap as a bug.
    /// It is therefore folded into the *first* sentence, because that is all
    /// `get_capability` and `search_capabilities` publish — they carry
    /// `first_sentence(description)` as the summary and drop the rest — so a
    /// second sentence would reach no agent on either compact surface. The
    /// test pins the published summary, not the raw description, so a later
    /// edit that splits the clause back out fails here.
    #[test]
    fn au3_part_b_tool_descriptions_name_the_lookahead_and_the_audio_report() {
        let tools = KinewrightMcp::tools().unwrap();
        let description = |name: &str| {
            tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("{name} is registered"))
                .description
                .clone()
                .unwrap_or_else(|| panic!("{name} carries a description"))
                .to_string()
        };
        let planner = description("plan_audio_normalization");
        assert!(
            planner.contains("compressor/gain/true-peak-limiter processing"),
            "{planner}"
        );
        assert!(!planner.contains("compressor/gain/limiter"), "{planner}");
        assert!(
            planner.contains(
                "on a bus that declares 5 ms of lookahead so a running playback stops and \
                 re-cues once when the plan is committed."
            ),
            "{planner}"
        );

        let summary = crate::runtime::capabilities(&tools)
            .into_iter()
            .find(|capability| capability.name == "plan_audio_normalization")
            .expect("the planner is a capability")
            .summary;
        assert!(
            summary.contains("re-cues"),
            "the re-cue warning must survive first_sentence: {summary}"
        );
        assert_eq!(summary, planner, "the description is one sentence");

        let queue = description("queue_export");
        assert!(
            queue.contains("normalize_loudness (default false)"),
            "{queue}"
        );
        assert!(
            queue.contains("every finished encode is measured for decoded loudness and true peak"),
            "{queue}"
        );

        let jobs = description("get_export_jobs");
        assert!(
            jobs.contains("the decoded audio loudness verification, and the normalization report"),
            "{jobs}"
        );
    }

    /// AU3 §6.4/B10: what `get_export_jobs` says about a job's audio.
    ///
    /// Two independent lines: a job can be measured without having been
    /// normalized (`target=none`, the common case) and a normalization report
    /// can sit beside a measurement that could not run. Both halves of the
    /// target are on the audio line, so `true_peak=` is never printed without
    /// the `ceiling=` it is judged against. The unavailable reasons
    /// stay off the text — arbitrary-length strings that would drown the
    /// summary — and live on the structured record instead.
    #[test]
    fn au3_export_job_lines_render_the_audio_measurement_and_the_report() {
        let target = DeliveryProfile::SourceMaster.loudness_target();
        let measured = kinewright_core::AudioLoudness {
            integrated_lufs_hundredths: Some(-2_298),
            sample_peak_dbfs_hundredths: Some(-320),
            sample_rate: 48_000,
            channels: 2,
            sample_frames: 240_000,
            momentary_max_lufs_hundredths: Some(-2_100),
            short_term_max_lufs_hundredths: Some(-2_200),
            loudness_range_lu_hundredths: Some(430),
            true_peak_dbtp_hundredths: Some(-300),
        };
        let mut record = au3_export_job_record(ExportJobId(4));
        record.audio_verification = Some(kinewright_core::DeliveryAudioVerification {
            output_path: record.output_path.clone(),
            measured,
            sample_rate: 48_000,
            channels: 2,
            sample_frames: 240_000,
            target: Some(target),
            exceptions: Vec::new(),
            technical_pass: true,
        });
        record.audio_report = Some(kinewright_core::ExportAudioReport {
            target,
            before: measured,
            after: measured,
            applied_gain_hundredths: 640,
            limiter_passes: 1,
            peak_reduction_hundredths: 0,
            on_target: true,
            skipped_reason: None,
        });

        assert_eq!(
            export_job_lines(std::slice::from_ref(&record)),
            "1 retained export job(s)\n\
             job 4 audio lufs=-2298 true_peak=-300 lra=430 target=-2300 ceiling=-100 \
             technical_pass=true\n\
             job 4 normalization gain=640 passes=1 reduction=0 on_target=true skipped=none"
        );

        let mut reference = au3_export_job_record(ExportJobId(5));
        reference.audio_verification = Some(kinewright_core::DeliveryAudioVerification {
            output_path: reference.output_path.clone(),
            measured: kinewright_core::AudioLoudness {
                integrated_lufs_hundredths: None,
                sample_peak_dbfs_hundredths: None,
                loudness_range_lu_hundredths: None,
                true_peak_dbtp_hundredths: None,
                ..measured
            },
            sample_rate: 48_000,
            channels: 2,
            sample_frames: 240_000,
            target: None,
            exceptions: Vec::new(),
            technical_pass: true,
        });
        assert_eq!(
            export_job_lines(std::slice::from_ref(&reference)),
            "1 retained export job(s)\n\
             job 5 audio lufs=none true_peak=none lra=none target=none ceiling=none \
             technical_pass=true"
        );

        // A skipped normalization is still a report, and it names its reason.
        let mut skipped = au3_export_job_record(ExportJobId(6));
        skipped.audio_report = Some(kinewright_core::ExportAudioReport {
            target,
            before: measured,
            after: measured,
            applied_gain_hundredths: 0,
            limiter_passes: 0,
            peak_reduction_hundredths: 0,
            on_target: false,
            skipped_reason: Some("shorter than one 400 ms gating block".to_owned()),
        });
        skipped.audio_verification_unavailable_reason = Some("not implemented".to_owned());
        assert_eq!(
            export_job_lines(std::slice::from_ref(&skipped)),
            "1 retained export job(s)\n\
             job 6 normalization gain=0 passes=0 reduction=0 on_target=false \
             skipped=shorter than one 400 ms gating block"
        );

        // A queue with nothing measured yet reads exactly as CC6 left it.
        assert_eq!(
            export_job_lines(&[au3_export_job_record(ExportJobId(1))]),
            "1 retained export job(s)"
        );
        assert_eq!(export_job_lines(&[]), "0 retained export job(s)");
    }

    /// A completed, unmeasured job record: CC6's shape with AU3's three fields
    /// absent, which is what a job that has only encoded looks like.
    fn au3_export_job_record(id: ExportJobId) -> ExportJobRecord {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let (_, document) = service.snapshot().unwrap();
        ExportJobRecord {
            id,
            output_path: PathBuf::from("/tmp/kinewright-au3.mp4"),
            profile: DeliveryProfile::SourceMaster,
            focus_x_percent: 50,
            focus_y_percent: 50,
            overwrite: false,
            state: crate::export_queue::ExportJobState::Completed,
            progress: crate::export_queue::ExportJobProgress::default(),
            conformance: kinewright_core::delivery_conformance(
                &document,
                DeliveryProfile::SourceMaster,
                DeliveryEncodeDepth::Eight,
                50,
                50,
            )
            .unwrap(),
            delivery_bit_depth: DeliveryEncodeDepth::Eight,
            error: None,
            verification: None,
            verification_unavailable_reason: None,
            verifying: false,
            audio_report: None,
            audio_verification: None,
            audio_verification_unavailable_reason: None,
        }
    }

    /// AU4 §6.1 rule 130's shape without a decoder: a 360-frame (12 s at
    /// 30 fps) document with a music track 1 and a dialogue track 2.
    fn au4_ducking_document() -> Document {
        let asset = MediaAsset {
            remote_locator: None,
            id: AssetId(1),
            path: PathBuf::from("duck.mp4"),
            name: "duck".to_owned(),
            duration: TimeCode(360),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::AudioVideo,
            resolution: Some((320, 180)),
            source_fingerprint: MediaSourceFingerprint::default(),
            color_description: ColorDescription::default(),
            assumed_from: None,
        };
        let clip = |id: u64| Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: AssetId(1),
            source_range: TimeCode::ZERO..TimeCode(360),
            content: kinewright_core::ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
        };
        Document {
            investigator: None,
            imported_from: Vec::new(),
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            color_context: kinewright_core::ColorContext::default(),
            lut_assets: Vec::new(),
            tracks: vec![
                Track {
                    id: TrackId(1),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: false,
                    clips: vec![clip(1)],
                },
                Track {
                    id: TrackId(2),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: false,
                    clips: vec![clip(2)],
                },
            ],
            media_pool: vec![asset],
            markers: Vec::new(),
            fps: Rational::new(30, 1).unwrap(),
            resolution: (320, 180),
            duration: TimeCode(360),
        }
    }

    /// Silence evidence on the dialogue clip, in project frames.
    fn au4_silence_spans(spans: &[(i64, i64)]) -> Vec<TimelineSilenceSpan> {
        spans
            .iter()
            .map(|(start, end)| TimelineSilenceSpan {
                asset: AssetId(1),
                track: TrackId(2),
                clip: ClipId(2),
                source_start: TimeCode(*start),
                source_end: TimeCode(*end),
                project_start: TimeCode(*start),
                project_end: TimeCode(*end),
            })
            .collect()
    }

    fn au4_ducking_args(replace: bool) -> AudioDuckingPlanArgs {
        AudioDuckingPlanArgs {
            music_track: TrackId(1),
            dialogue_tracks: vec![TrackId(2)],
            depth_tenth_db: None,
            attack_milliseconds: None,
            release_milliseconds: None,
            hold_milliseconds: None,
            range: None,
            replace,
        }
    }

    /// A scripted `mix_levels` that answers every track with one loudness and
    /// records the ranges it was asked for.
    /// AU5 §3.8: a scripted `mix_window_levels` whose level is a function of
    /// the window INDEX — window `i` reads `base - i` hundredths — recording
    /// each call so "one pass per track" is asserted rather than assumed.
    ///
    /// The level varies by index deliberately. A flat level would satisfy any
    /// index arithmetic at all, including an off-by-one or a read of the wrong
    /// window entirely, so `clip_window_levels`' load-bearing claim — that
    /// only windows lying wholly inside a clip are read, and neither level can
    /// mix in the neighbour's audio across a cut — would be untestable. One
    /// hundredth of a dB per window is enough to separate neighbours and small
    /// enough that every window over a twelve-second fixture stays well above
    /// the -4,000 default threshold.
    fn au5_window_levels_double(
        calls: Arc<Mutex<Vec<(MixSpectrumPoint, u32, u32)>>>,
        base: i32,
    ) -> MixWindowLevelsDouble {
        Box::new(move |document: &Document, request: &MixWindowRequest| {
            calls.lock().unwrap().push((
                request.point,
                request.window_milliseconds,
                request.hop_milliseconds,
            ));
            let range = request
                .range
                .clone()
                .unwrap_or(TimeCode::ZERO..document.duration);
            let rate = MIX_MEASUREMENT_SAMPLE_RATE;
            let window_samples = u64::from(request.window_milliseconds) * rate / 1_000;
            let span = u64::try_from(range.end.0 - range.start.0).unwrap_or(0);
            let samples = span * rate * u64::from(document.fps.denominator())
                / u64::from(document.fps.numerator());
            let windows = usize::try_from(samples / window_samples).unwrap_or(0);
            Ok(MixWindowLevelReport {
                range,
                point: request.point,
                sample_rate: u32::try_from(MIX_MEASUREMENT_SAMPLE_RATE).unwrap(),
                window_milliseconds: request.window_milliseconds,
                hop_milliseconds: request.hop_milliseconds,
                windows: (0..windows)
                    .map(|index| Some(base - i32::try_from(index).unwrap_or(i32::MAX)))
                    .collect(),
            })
        })
    }

    fn au4_mix_levels_double(
        calls: Arc<Mutex<Vec<std::ops::Range<TimeCode>>>>,
        loudness: i32,
        true_peak: i32,
    ) -> MixLevelsDouble {
        Box::new(move |document: &Document, request: &MixLevelRequest| {
            let range = request
                .range
                .clone()
                .unwrap_or(TimeCode::ZERO..document.duration);
            calls.lock().unwrap().push(range.clone());
            Ok(MixLevelReport {
                range,
                any_solo: false,
                tracks: document
                    .tracks
                    .iter()
                    .map(|track| TrackLevels {
                        track: track.id,
                        kind: track.kind,
                        mix: document.track_mix(track.id),
                        audible: true,
                        bus: None,
                        levels: AudioLoudness {
                            integrated_lufs_hundredths: Some(loudness),
                            sample_peak_dbfs_hundredths: Some(true_peak),
                            sample_rate: 48_000,
                            channels: 2,
                            sample_frames: 19_200,
                            momentary_max_lufs_hundredths: None,
                            short_term_max_lufs_hundredths: None,
                            loudness_range_lu_hundredths: None,
                            true_peak_dbtp_hundredths: Some(true_peak),
                        },
                    })
                    .collect(),
                buses: Vec::new(),
                master: AudioLoudness {
                    integrated_lufs_hundredths: Some(loudness),
                    sample_peak_dbfs_hundredths: Some(true_peak),
                    sample_rate: 48_000,
                    channels: 2,
                    sample_frames: 19_200,
                    momentary_max_lufs_hundredths: None,
                    short_term_max_lufs_hundredths: None,
                    loudness_range_lu_hundredths: None,
                    true_peak_dbtp_hundredths: Some(true_peak),
                },
            })
        })
    }

    fn au4_service(document: Document, analysis: NoopMedia) -> KinewrightMcp {
        let core = Core::for_test(document).unwrap();
        let playback: Arc<dyn Playback> = Arc::new(NoopMedia::default());
        KinewrightMcp::configured(
            core,
            playback,
            Arc::new(analysis),
            None,
            ConfirmationBroker::default(),
            false,
            Arc::new(RwLock::new(None)),
            Arc::new(RwLock::new(IncidentLog::default())),
        )
    }

    /// AU4 §7 B11, rule 126: the merged windows and the four `Linear` keys per
    /// window, at the 5 / 12 / 6 frames the 150 / 400 / 200 ms defaults give at
    /// 30 fps.
    #[test]
    fn au4_ducking_windows_carry_four_linear_keys_per_merged_span() {
        let fps = Rational::new(30, 1).unwrap();
        assert_eq!(milliseconds_to_project_frames(150, fps), 5, "attack");
        assert_eq!(milliseconds_to_project_frames(400, fps), 12, "release");
        assert_eq!(milliseconds_to_project_frames(200, fps), 6, "hold");

        let document = au4_ducking_document();
        let dialogue = BTreeSet::from([TrackId(2)]);
        let spoken = dialogue_spoken_spans(
            &document,
            &dialogue,
            &au4_silence_spans(&[(0, 60), (120, 360)]),
            &[],
            &BTreeSet::new(),
        );
        assert_eq!(spoken, vec![TimeCode(60)..TimeCode(120)]);

        let windows = ducking_windows(&spoken, 6, 5, 12, document.duration);
        assert_eq!(
            windows,
            vec![TimeCode(60)..TimeCode(126)],
            "the hold extends the floor 6 frames past the last spoken frame"
        );
        let curve = ducking_curve(
            &windows,
            0,
            -120,
            5,
            12,
            ducking_key_bounds(&document, None),
        )
        .unwrap();
        assert_eq!(
            curve
                .keyframes
                .iter()
                .map(|key| (key.at.0, key.value, key.interpolation))
                .collect::<Vec<_>>(),
            vec![
                (55, 0, KeyframeInterpolation::Linear),
                (60, -120, KeyframeInterpolation::Linear),
                (126, -120, KeyframeInterpolation::Linear),
                (138, 0, KeyframeInterpolation::Linear),
            ],
            "(a - attack, u) (a, d) (b, d) (b + release, u)"
        );
        // The floor really is flat over `[a, b)`: rule 128.2's premise.
        assert_eq!(curve.value_at(TimeCode(60)), Some(-120));
        assert_eq!(curve.value_at(TimeCode(125)), Some(-120));

        // Two spans whose held floors touch merge into one window.
        assert_eq!(
            ducking_windows(
                &[TimeCode(60)..TimeCode(120), TimeCode(124)..TimeCode(180),],
                6,
                5,
                12,
                document.duration,
            ),
            vec![TimeCode(60)..TimeCode(186)]
        );
        let clamped = ducking_curve(
            &[TimeCode(0)..TimeCode(20)],
            0,
            -120,
            5,
            12,
            ducking_key_bounds(&document, None),
        )
        .unwrap();
        assert_eq!(clamped.keyframes[0].at, TimeCode(0));
        assert_eq!(
            clamped.keyframes[0].value, -120,
            "dedupe is last-wins, so the clamped floor key wins the frame"
        );
        assert_eq!(clamped.keyframes.len(), 3);
    }

    /// AU4 §7 B11, rule 124: the curve is keyed RELATIVE to the stored scalar.
    ///
    /// A planner that keyed around `0 / depth` on a track the editor had
    /// already pulled to -60 dB would raise the un-ducked music by 60 dB.
    #[test]
    fn au4_ducking_keys_relative_to_the_parked_scalar() {
        for (parked, depth, expected) in [
            (0, -120, -120),
            (-350, -120, -470),
            // Parked at the ceiling: the duck is still 12 dB down from it.
            (120, -120, 0),
            // Clamped at the floor, but still 4.5 dB under the parked level.
            (-555, -120, -600),
        ] {
            let mut document = au4_ducking_document();
            document.audio_mix.tracks.push(TrackMix {
                gain_tenth_db: parked,
                ..TrackMix::neutral(TrackId(1))
            });
            let settings = ducking_settings(
                &document,
                &AudioDuckingPlanArgs {
                    depth_tenth_db: Some(depth),
                    ..au4_ducking_args(false)
                },
            )
            .unwrap();
            assert_eq!(settings.parked_gain_tenth_db, parked);
            assert_eq!(
                settings.ducked_gain_tenth_db, expected,
                "parked {parked} + depth {depth}"
            );
        }
        let mut document = au4_ducking_document();
        document.audio_mix.tracks.push(TrackMix {
            gain_tenth_db: 120,
            ..TrackMix::neutral(TrackId(1))
        });
        for depth in [200, 0] {
            assert_eq!(
                ducking_settings(
                    &document,
                    &AudioDuckingPlanArgs {
                        depth_tenth_db: Some(depth),
                        ..au4_ducking_args(false)
                    },
                )
                .unwrap_err(),
                format!("depth_tenth_db must be negative; got {depth}"),
            );
        }
    }

    /// AU4 §7 B11, rule 124: a duck that leaves the music where it was parked
    /// is refused rather than committed as a no-op curve.
    ///
    /// A track already parked on the -60 dB floor clamps `parked + depth` back
    /// onto `parked`. `ducking_flat_spans` then tests `value == ducked` first,
    /// so every flat span lands in `ducked`, `unducked` comes back empty, and
    /// the plan commits a scalar-replacing no-op, fabricates one "dialogue
    /// window" over the whole project, and blames the null measurement on the
    /// window length.
    #[test]
    fn au4_ducking_refuses_a_depth_that_leaves_the_music_at_its_parked_level() {
        let mut document = au4_ducking_document();
        document.audio_mix.tracks.push(TrackMix {
            gain_tenth_db: -600,
            ..TrackMix::neutral(TrackId(1))
        });
        assert_eq!(
            ducking_settings(
                &document,
                &AudioDuckingPlanArgs {
                    depth_tenth_db: Some(-120),
                    ..au4_ducking_args(false)
                },
            )
            .unwrap_err(),
            "depth_tenth_db -120 leaves the music at its parked -600 tenth dB; nothing to duck",
        );
    }

    /// AU4 §7 B11, rules 125 and 127: an existing gain curve is refused by
    /// name unless `replace: true`, and an envelope-only plan raises no
    /// confirmation.
    #[test]
    fn au4_plan_audio_ducking_refuses_an_existing_gain_curve_unless_replace() {
        let mut document = au4_ducking_document();
        document.audio_mix.tracks.push(TrackMix {
            gain_curve: Some(AutomationCurve {
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: -50,
                    interpolation: KeyframeInterpolation::Linear,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            }),
            ..TrackMix::neutral(TrackId(1))
        });
        let analysis = NoopMedia {
            silence_ready: BTreeSet::from([AssetId(1)]),
            timeline_silences: au4_silence_spans(&[(0, 60), (120, 360)]),
            mix_levels: Some(au4_mix_levels_double(
                Arc::new(Mutex::new(Vec::new())),
                -1_600,
                -300,
            )),
            ..NoopMedia::default()
        };
        let service = au4_service(document.clone(), analysis);

        let refused = service
            .plan_audio_ducking(&au4_ducking_args(false))
            .unwrap();
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert_eq!(
            refused.content[0].as_text().unwrap().text,
            "track 1 already carries a gain curve; clear it or pass replace: true"
        );

        let replaced = service.plan_audio_ducking(&au4_ducking_args(true)).unwrap();
        assert_eq!(replaced.is_error, Some(false), "{replaced:?}");
        let body = replaced.structured_content.as_ref().unwrap();
        assert_eq!(body["keyframe_count"], 4);
        assert!(!body["prepared_edit_plan"]["plan_id"].is_null(), "{body}");

        assert_eq!(
            plan_confirmation_description(
                &document,
                &[Operation::SetTrackAutomation {
                    track: TrackId(1),
                    parameter: TRACK_AUTOMATION_PARAMETERS[0].to_owned(),
                    curve: Some(AutomationCurve {
                        keyframes: vec![Keyframe {
                            at: TimeCode::ZERO,
                            value: 0,
                            interpolation: KeyframeInterpolation::Linear,
                            tangent_in: 0,
                            tangent_out: 0,
                        }],
                    }),
                }],
            ),
            None
        );
    }

    /// AU4 §7 B11, rule 128.2: a 100 ms speech span gives a 300 ms floor, one
    /// gating block short, so `measured` is null with a reason — and the plan
    /// still commits.
    #[test]
    fn au4_plan_audio_ducking_reports_measured_null_on_a_short_window() {
        let document = au4_ducking_document();
        let analysis = NoopMedia {
            silence_ready: BTreeSet::from([AssetId(1)]),
            // 100 ms of speech at 30 fps is 3 frames; 3 + 6 hold = 9 < 12.
            timeline_silences: au4_silence_spans(&[(0, 60), (63, 360)]),
            mix_levels: Some(au4_mix_levels_double(
                Arc::new(Mutex::new(Vec::new())),
                -1_600,
                -300,
            )),
            ..NoopMedia::default()
        };
        let service = au4_service(document, analysis);
        let planned = service
            .plan_audio_ducking(&au4_ducking_args(false))
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(
            body["windows"],
            json!([{"start_frame": 60, "end_frame": 69}])
        );
        assert_eq!(body["measured"], serde_json::Value::Null);
        let reason = body["measurement_unavailable_reason"].as_str().unwrap();
        assert!(
            reason.contains("no ducked window is 12 project frames long"),
            "{reason}"
        );
        assert!(
            !body["prepared_edit_plan"]["plan_id"].is_null(),
            "the curve is still correct and still worth committing: {body}"
        );
        assert!(
            planned.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("measurement unavailable"),
            "{planned:?}"
        );

        let curve = ducking_curve(
            &[TimeCode(60)..TimeCode(72)],
            0,
            -120,
            5,
            12,
            ducking_key_bounds(&au4_ducking_document(), None),
        )
        .unwrap();
        let (ducked_windows, unducked_windows) = ducking_flat_spans(&curve, 0, -120, TimeCode(360));
        assert_eq!(ducked_windows, vec![TimeCode(60)..TimeCode(72)]);
        assert_eq!(
            unducked_windows,
            vec![TimeCode::ZERO..TimeCode(55), TimeCode(84)..TimeCode(360)]
        );
        let (ducked, unducked) =
            ducking_measurement_windows(&ducked_windows, &unducked_windows, 12);
        assert_eq!(ducked, Some(TimeCode(60)..TimeCode(72)));
        assert_eq!(unducked, Some(TimeCode(84)..TimeCode(360)));
    }

    /// AU4 §7 B11, rules 126 and 129: `range` restricts which dialogue spans
    /// are considered and clamps the emitted curve, never the measurement, and
    /// is echoed in structured content.
    #[test]
    fn au4_plan_audio_ducking_range_restricts_spans_and_clamps_the_curve() {
        let document = au4_ducking_document();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let analysis = NoopMedia {
            silence_ready: BTreeSet::from([AssetId(1)]),
            // Speech at 60..120 and again at 240..300.
            timeline_silences: au4_silence_spans(&[(0, 60), (120, 240), (300, 360)]),
            mix_levels: Some(au4_mix_levels_double(Arc::clone(&calls), -1_600, -300)),
            ..NoopMedia::default()
        };
        let service = au4_service(document, analysis);
        let planned = service
            .plan_audio_ducking(&AudioDuckingPlanArgs {
                range: Some(TranscriptRangeArgs {
                    start: TimeCode::ZERO,
                    end: TimeCode(130),
                }),
                ..au4_ducking_args(false)
            })
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(
            body["range"],
            json!({"start_frame": 0, "end_frame": 130}),
            "rule 129 echoes the window back"
        );
        assert_eq!(
            body["windows"],
            json!([{"start_frame": 60, "end_frame": 126}]),
            "the 240..300 span is outside the range and is not considered"
        );
        // The release key at 138 clamps to the range's last frame, 129.
        assert_eq!(body["keyframe_count"], 4);
        assert_eq!(
            ducking_curve(
                &[TimeCode(60)..TimeCode(126)],
                0,
                -120,
                5,
                12,
                ducking_key_bounds(
                    &au4_ducking_document(),
                    Some(&(TimeCode::ZERO..TimeCode(130)))
                ),
            )
            .unwrap()
            .keyframes
            .iter()
            .map(|key| (key.at.0, key.value))
            .collect::<Vec<_>>(),
            vec![(55, 0), (60, -120), (126, -120), (129, 0)]
        );

        let measured = calls.lock().unwrap().clone();
        assert!(
            measured.iter().any(|range| range.end > TimeCode(130)),
            "{measured:?}"
        );
        assert!(body["measured"]["delta_hundredths"].is_i64(), "{body}");

        let plan_id = body["prepared_edit_plan"]["plan_id"].clone();
        let committed = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({"plan_id": plan_id, "expected_revision": 0})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(committed.is_error, Some(false), "{committed:?}");
        let curve = service
            .snapshot()
            .unwrap()
            .1
            .track_mix(TrackId(1))
            .gain_curve
            .expect("the plan commits a gain curve on the music track");
        assert_eq!(
            curve.keyframes.last().unwrap().at,
            TimeCode(129),
            "the release key at 138 is clamped to the range's last frame: {curve:?}"
        );
    }

    /// AU4 §7 B11, rule 126: two windows whose ramps would cross merge into
    /// one flat floor.
    ///
    /// At the 150 / 400 / 200 ms defaults a 0.5 s pause between two spoken
    /// spans leaves a 9-frame gap between the held floors and 17 frames of
    /// ramp to fit into it. Emitting both ramps would put two un-ducked keys
    /// around the second window's start and un-duck the music *inside* the
    /// next line of dialogue, so the two windows merge instead.
    #[test]
    fn au4_ducking_merges_windows_whose_ramps_would_overlap() {
        let document = au4_ducking_document();
        // 30 fps: frames 90..105 are exactly the 0.5 s pause.
        let windows = ducking_windows(
            &[TimeCode(60)..TimeCode(90), TimeCode(105)..TimeCode(135)],
            6,
            5,
            12,
            document.duration,
        );
        assert_eq!(
            windows,
            vec![TimeCode(60)..TimeCode(141)],
            "the held floors are 9 frames apart, shorter than attack + release = 17"
        );
        let curve = ducking_curve(
            &windows,
            0,
            -120,
            5,
            12,
            ducking_key_bounds(&document, None),
        )
        .unwrap();
        assert_eq!(
            curve
                .keyframes
                .iter()
                .map(|key| (key.at.0, key.value))
                .collect::<Vec<_>>(),
            vec![(55, 0), (60, -120), (141, -120), (153, 0)]
        );
        for frame in (60..90).chain(105..135) {
            assert_eq!(curve.value_at(TimeCode(frame)), Some(-120), "frame {frame}");
        }
        // No un-ducked key lands between the two windows.
        assert!(
            !curve
                .keyframes
                .iter()
                .any(|key| key.value == 0 && (60..=141).contains(&key.at.0)),
            "{curve:?}"
        );
        for frame in 55..60 {
            assert!(
                curve.value_at(TimeCode(frame)) > curve.value_at(TimeCode(frame + 1)),
                "the attack ramp falls at frame {frame}"
            );
        }
        for frame in 141..153 {
            assert!(
                curve.value_at(TimeCode(frame)) < curve.value_at(TimeCode(frame + 1)),
                "the release ramp rises at frame {frame}"
            );
        }
        let boundary = ducking_windows(
            &[TimeCode(60)..TimeCode(90), TimeCode(113)..TimeCode(143)],
            6,
            5,
            12,
            document.duration,
        );
        assert_eq!(
            boundary,
            vec![TimeCode(60)..TimeCode(96), TimeCode(113)..TimeCode(149)],
            "a gap of exactly attack + release = 17 keeps the two windows apart"
        );
        assert_eq!(
            ducking_curve(
                &boundary,
                0,
                -120,
                5,
                12,
                ducking_key_bounds(&document, None),
            )
            .unwrap()
            .keyframes
            .iter()
            .map(|key| (key.at.0, key.value))
            .collect::<Vec<_>>(),
            vec![
                (55, 0),
                (60, -120),
                (96, -120),
                (108, 0),
                (113, -120),
                (149, -120),
                (161, 0)
            ],
            "one un-ducked key at 108, not two: the touch has no width"
        );
    }

    /// AU4 §7 B11, rule 126: at the upper bound the ducked value wins the
    /// collision, so the last window keeps its floor.
    ///
    /// `b` and `b + release` clamp onto the same frame both when the dialogue
    /// reaches the end of the project and when the window straddles
    /// `range.end`. Last-wins would keep the un-ducked key there and ramp the
    /// music back *up* across the whole final window.
    #[test]
    fn au4_ducking_prefers_the_ducked_floor_at_the_upper_bound() {
        let document = au4_ducking_document();
        let keys = |curve: &AutomationCurve| {
            curve
                .keyframes
                .iter()
                .map(|key| (key.at.0, key.value))
                .collect::<Vec<_>>()
        };
        // Dialogue that runs to the end of the project.
        let to_the_end = ducking_curve(
            &[TimeCode(300)..TimeCode(360)],
            0,
            -120,
            5,
            12,
            ducking_key_bounds(&document, None),
        )
        .unwrap();
        assert_eq!(
            keys(&to_the_end),
            vec![(295, 0), (300, -120), (359, -120)],
            "the release key is not emitted when b reaches the upper bound"
        );
        assert_eq!(to_the_end.value_at(TimeCode(359)), Some(-120));
        // A window straddling `range.end` clamps exactly the same way.
        let straddle = ducking_curve(
            &[TimeCode(150)..TimeCode(250)],
            0,
            -120,
            5,
            12,
            ducking_key_bounds(&document, Some(&(TimeCode(100)..TimeCode(200)))),
        )
        .unwrap();
        assert_eq!(keys(&straddle), vec![(145, 0), (150, -120), (199, -120)]);
        assert_eq!(
            straddle.value_at(TimeCode(199)),
            Some(-120),
            "the in-range part of the window stays on the floor"
        );
    }

    /// AU4 §7 B11, rule 128.2: `windows` and `measured` describe the curve
    /// that is committed, not the merged spans it was built from.
    ///
    /// The straddle case is the sharpest: the merged span is `[150, 250)`,
    /// but the curve that lands is ducked from 150 to the end of the project,
    /// because the release key would have clamped onto the floor key.
    #[test]
    fn au4_plan_audio_ducking_reports_the_windows_of_the_committed_curve() {
        let document = au4_ducking_document();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let analysis = NoopMedia {
            silence_ready: BTreeSet::from([AssetId(1)]),
            timeline_silences: au4_silence_spans(&[(0, 150), (244, 360)]),
            mix_levels: Some(au4_mix_levels_double(Arc::clone(&calls), -1_600, -300)),
            ..NoopMedia::default()
        };
        let service = au4_service(document, analysis);
        let planned = service
            .plan_audio_ducking(&AudioDuckingPlanArgs {
                range: Some(TranscriptRangeArgs {
                    start: TimeCode(100),
                    end: TimeCode(200),
                }),
                ..au4_ducking_args(false)
            })
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(body["keyframe_count"], 3);
        assert_eq!(
            body["windows"],
            json!([{"start_frame": 150, "end_frame": 360}]),
            "the reported window is the curve's flat floor, not the merged span: {body}"
        );
        assert!(body["measured"]["delta_hundredths"].is_i64(), "{body}");
        assert_eq!(
            body["measurement_unavailable_reason"],
            serde_json::Value::Null
        );

        let plan_id = body["prepared_edit_plan"]["plan_id"].clone();
        let committed = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({"plan_id": plan_id, "expected_revision": 0})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(committed.is_error, Some(false), "{committed:?}");
        let curve = service
            .snapshot()
            .unwrap()
            .1
            .track_mix(TrackId(1))
            .gain_curve
            .expect("the plan commits a gain curve on the music track");
        assert_eq!(
            curve
                .keyframes
                .iter()
                .map(|key| (key.at.0, key.value))
                .collect::<Vec<_>>(),
            vec![(145, 0), (150, -120), (199, -120)]
        );
        for frame in [150, 199, 250, 359] {
            assert_eq!(
                curve.value_at(TimeCode(frame)),
                Some(-120),
                "the committed curve is ducked at frame {frame}"
            );
        }
        // Both measurement windows were taken from that curve.
        let measured = calls.lock().unwrap().clone();
        assert!(
            measured.contains(&(TimeCode(150)..TimeCode(360))),
            "the ducked window: {measured:?}"
        );
        assert!(
            measured.contains(&(TimeCode::ZERO..TimeCode(145))),
            "the un-ducked window: {measured:?}"
        );
    }

    /// AU4 §7 B11, rule 126: a video-only clip on a dialogue track is skipped
    /// by name, not read as one long spoken span.
    ///
    /// `request_silences` answers `NoAudio` for an asset with no audio
    /// stream, so `timeline_silences` returns nothing for the clip and the
    /// silence-first complement would otherwise make its whole extent speech
    /// — ducking the music under B-roll with no warning.
    #[test]
    fn au4_plan_audio_ducking_skips_a_video_only_dialogue_clip() {
        let mut document = au4_ducking_document();
        document.media_pool.push(MediaAsset {
            remote_locator: None,
            id: AssetId(2),
            path: PathBuf::from("broll.mp4"),
            name: "broll".to_owned(),
            duration: TimeCode(360),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::Video,
            resolution: Some((320, 180)),
            source_fingerprint: MediaSourceFingerprint::default(),
            color_description: ColorDescription::default(),
            assumed_from: None,
        });
        document.tracks.push(Track {
            id: TrackId(3),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(3),
                asset: AssetId(2),
                source_range: TimeCode::ZERO..TimeCode(360),
                content: kinewright_core::ClipContent::Media,
                timeline_start: TimeCode::ZERO,
                effects: Vec::new(),
                transition_in: None,
                link: None,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
            }],
        });
        let analysis = NoopMedia {
            silence_ready: BTreeSet::from([AssetId(1)]),
            timeline_silences: au4_silence_spans(&[(0, 60), (120, 360)]),
            mix_levels: Some(au4_mix_levels_double(
                Arc::new(Mutex::new(Vec::new())),
                -1_600,
                -300,
            )),
            ..NoopMedia::default()
        };
        let service = au4_service(document, analysis);
        let planned = service
            .plan_audio_ducking(&AudioDuckingPlanArgs {
                dialogue_tracks: vec![TrackId(2), TrackId(3)],
                ..au4_ducking_args(false)
            })
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(
            body["windows"],
            json!([{"start_frame": 60, "end_frame": 126}]),
            "only the audio clip's speech ducks: {body}"
        );
        let skipped = body["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1, "{body}");
        assert_eq!(skipped[0]["clip"], 3);
        assert_eq!(skipped[0]["track"], 3);
        assert_eq!(
            skipped[0]["reason"],
            "asset 2 carries no audio stream, so this clip cannot contain dialogue"
        );
    }

    /// AU4 §7 B12, rule 128.1: one loudness gating block is 19,200 sample
    /// frames at 48 kHz, 400 ms, 12 project frames at 30 fps.
    ///
    /// Rule 131 made this the *fade* window too; AU5 §3.8 rule 67 / §0 R80
    /// did not, so what is pinned here is the ducking planner's block and the
    /// rate conversion `plan_clip_fades` still shares with it, not a fade
    /// window.
    #[test]
    fn au4_the_gating_block_is_400_ms() {
        assert_eq!(kinewright_media::LOUDNESS_GATING_BLOCK_FRAMES, 19_200);
        assert_eq!(
            kinewright_media::LOUDNESS_GATING_BLOCK_FRAMES * 1_000 / MIX_MEASUREMENT_SAMPLE_RATE,
            400,
            "19,200 sample frames at 48 kHz is 400 ms"
        );
        assert_eq!(
            gating_block_project_frames(Rational::new(30, 1).unwrap()),
            12
        );
        assert_eq!(
            gating_block_project_frames(Rational::new(60, 1).unwrap()),
            24
        );
        assert_eq!(
            gating_block_project_frames(Rational::new(24_000, 1_001).unwrap()),
            10,
            "23.976 fps rounds up, because a short range is refused outright"
        );
        // Rule 132's default fade is one frame at 30 fps.
        assert_eq!(
            milliseconds_to_project_frames(20, Rational::new(30, 1).unwrap()),
            1
        );
        // Rule 132's clamp: the pair never overruns the clip.
        assert_eq!(
            clamp_fade_pair(TimeCode(10), TimeCode(10), TimeCode(12)),
            (TimeCode(10), TimeCode(2))
        );
        assert_eq!(
            clamp_fade_pair(TimeCode(30), TimeCode(4), TimeCode(12)),
            (TimeCode(12), TimeCode(0))
        );
    }

    /// AU4 §7 B12, as rewritten by AU5 §3.8 rule 67: `plan_clip_fades`
    /// proposes `SetClipAudio` fade frames only, never overwrites a non-zero
    /// fade, and measures every clip in **one** `mix_window_levels` pass per
    /// track instead of two 400 ms renders per clip.
    ///
    /// AU4's debt is discharged here in the arm that changes: the 6-frame clip
    /// AU4 had to skip — "shorter than the 12-frame loudness gating block the
    /// mix measurement refuses to go under" — is measured now, because the
    /// window is the 20 ms fade rather than a 400 ms gating block. The second
    /// arm keeps the short-clip refusal honest at the only length that can
    /// still trip it.
    #[test]
    #[allow(clippy::too_many_lines)]
    fn au4_plan_clip_fades_proposes_fades_and_measures_in_one_pass() {
        let mut document = au4_ducking_document();
        document.tracks[1].clips[0].source_range = TimeCode::ZERO..TimeCode(60);
        document.tracks[1].clips[0].audio_fade_in_frames = TimeCode(4);
        let short = |id: u64, start: i64, frames: i64| Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(id),
            asset: AssetId(1),
            source_range: TimeCode::ZERO..TimeCode(frames),
            content: kinewright_core::ClipContent::Media,
            timeline_start: TimeCode(start),
            effects: Vec::new(),
            transition_in: None,
            link: None,
            audio_gain_tenth_db: -35,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
        };
        document.tracks[1].clips.push(short(3, 60, 6));
        document.tracks[1].clips.push(short(4, 66, 4));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let analysis = NoopMedia {
            mix_window_levels: Some(au5_window_levels_double(Arc::clone(&calls), -1_000)),
            ..NoopMedia::default()
        };
        let service = au4_service(document.clone(), analysis);
        let planned = service
            .plan_clip_fades(&ClipFadesPlanArgs {
                tracks: Some(vec![TrackId(2)]),
                threshold_dbfs_hundredths: None,
                fade_milliseconds: None,
            })
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let body = planned.structured_content.as_ref().unwrap();
        // The window is the default 20 ms fade, not a gating block.
        assert_eq!(body["window_milliseconds"], 20);
        assert_eq!(body["window_sample_frames"], 960);
        assert_eq!(body["window_project_frames"], 1);
        assert_eq!(body["fade_frames"], 1);
        assert_eq!(body["threshold_dbfs_hundredths"], -4_000);
        assert_eq!(body["skipped"], json!([]), "{body}");
        let clips = body["clips"].as_array().unwrap();
        assert_eq!(clips.len(), 3, "{body}");
        assert_eq!(clips[0]["clip"], 2);
        assert_eq!(clips[0]["fade_in_frames"], 4, "a non-zero fade is kept");
        assert_eq!(clips[0]["fade_out_frames"], 1);
        assert_eq!(clips[0]["head_dbfs_hundredths"], -1_000, "window 0");
        assert_eq!(clips[0]["tail_dbfs_hundredths"], -1_099, "window 99");
        assert_eq!(clips[1]["clip"], 3);
        assert_eq!(
            clips[1]["head_dbfs_hundredths"], -1_100,
            "window 100, the first that starts inside clip 3 rather than 99, \
             which belongs to the clip before the cut"
        );
        assert_eq!(clips[1]["tail_dbfs_hundredths"], -1_109, "window 109");
        assert_eq!(clips[2]["clip"], 4);
        assert_eq!(clips[2]["head_dbfs_hundredths"], -1_110, "window 110");
        assert_eq!(
            clips[2]["tail_dbfs_hundredths"], -1_115,
            "window 115, the last that ends inside clip 4; window 116 would \
             run past its end at sample 112 000"
        );
        assert!(!body["prepared_edit_plan"]["plan_id"].is_null(), "{body}");
        let measured = calls.lock().unwrap().clone();
        assert_eq!(
            measured,
            vec![(MixSpectrumPoint::Track(TrackId(2)), 20, 20)],
            "one short-window pass per track, not two renders per clip"
        );

        let calls = Arc::new(Mutex::new(Vec::new()));
        let analysis = NoopMedia {
            mix_window_levels: Some(au5_window_levels_double(Arc::clone(&calls), -1_000)),
            ..NoopMedia::default()
        };
        let service = au4_service(document, analysis);
        let planned = service
            .plan_clip_fades(&ClipFadesPlanArgs {
                tracks: Some(vec![TrackId(2)]),
                threshold_dbfs_hundredths: None,
                fade_milliseconds: Some(200),
            })
            .unwrap();
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(body["window_milliseconds"], 200);
        assert_eq!(body["window_project_frames"], 6);
        assert_eq!(body["window_sample_frames"], 9_600);
        let skipped = body["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1, "{body}");
        assert_eq!(skipped[0]["clip"], 4);
        assert_eq!(
            skipped[0]["reason"],
            "clip is 4 project frames and holds no whole 200 ms measurement window",
            "R80(iii)'s predicate: clip 4 spans samples 105 600..112 000 and a \
             200 ms window is 9 600, so the first window starting inside it is \
             11 and the last ending inside it is 10 — it holds none, which is \
             not the same claim as being shorter than one"
        );
        assert_eq!(
            calls.lock().unwrap().clone(),
            vec![(MixSpectrumPoint::Track(TrackId(2)), 200, 200)],
        );
    }

    /// AU5 §0 R87(i): `clip_window_levels` converts each absolute bound and
    /// subtracts, so a report whose range does not start at frame 0 still
    /// lands on the grid `measure_mix_window_levels` laid down.
    ///
    /// The claim is only falsifiable at a non-integer sample-per-frame rate.
    /// At 30000/1001 and 48 kHz a project frame is 1 601.6 sample frames, so
    /// `frame_to_samples(2) = 3 203` (truncated from 3 203.2) and
    /// `frame_to_samples(5) = 8 008` (exact): converting then subtracting puts
    /// frame 5 at stem sample **4 805**, while subtracting then converting
    /// would truncate 4 804.8 to **4 804**. Against a 100 ms = 4 800-sample
    /// window that one sample is a whole window index — `⌈4805/4800⌉ = 2`
    /// against `⌈4804/4800⌉ = 1` — so the head level below is the one
    /// assertion that separates the two spellings.
    #[test]
    fn au5_clip_window_levels_offsets_against_a_non_zero_range_start() {
        let fps = Rational::new(30_000, 1_001).unwrap();
        let report = MixWindowLevelReport {
            range: TimeCode(2)..TimeCode(20),
            point: MixSpectrumPoint::Master,
            sample_rate: 48_000,
            window_milliseconds: 100,
            hop_milliseconds: 100,
            windows: (0..6_i32).map(|index| Some(-index)).collect(),
        };
        assert_eq!(
            kinewright_media::frame_to_samples(TimeCode(5), 48_000, fps)
                - kinewright_media::frame_to_samples(report.range.start, 48_000, fps),
            4_805,
            "convert then subtract"
        );
        assert_eq!(
            kinewright_media::frame_to_samples(TimeCode(3), 48_000, fps),
            4_804,
            "subtract then convert, the spelling R87(i) rejects"
        );
        assert_eq!(
            clip_window_levels(&report, TimeCode(5), TimeCode(20), fps),
            Some((Some(-2), Some(-5))),
            "head is window 2, not window 1; tail is window 5, the last ending \
             inside the clip"
        );
        // A clip holding no whole window is `None`, not window 0 by accident.
        assert_eq!(
            clip_window_levels(&report, TimeCode(5), TimeCode(6), fps),
            None
        );
    }

    /// AU4 §7 B12: below the threshold nothing is proposed, the planner says
    /// so rather than preparing an empty plan, and the per-clip evidence for
    /// the clips it could not measure survives that branch.
    ///
    /// AU5 §3.8 rule 67 moves the length that trips the short-clip arm, so the
    /// unmeasurable clip here is 4 frames against a 200 ms window rather than
    /// 6 against a 400 ms gating block; the branch it proves is the same one.
    #[test]
    fn au4_plan_clip_fades_proposes_nothing_under_the_threshold() {
        let mut document = au4_ducking_document();
        document.tracks[1].clips[0].source_range = TimeCode::ZERO..TimeCode(60);
        document.tracks[1].clips.push(Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(3),
            asset: AssetId(1),
            source_range: TimeCode::ZERO..TimeCode(4),
            content: kinewright_core::ClipContent::Media,
            timeline_start: TimeCode(60),
            effects: Vec::new(),
            transition_in: None,
            link: None,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
        });
        let calls = Arc::new(Mutex::new(Vec::new()));
        let analysis = NoopMedia {
            mix_window_levels: Some(au5_window_levels_double(Arc::clone(&calls), -5_000)),
            ..NoopMedia::default()
        };
        let service = au4_service(document, analysis);
        let planned = service
            .plan_clip_fades(&ClipFadesPlanArgs {
                tracks: None,
                threshold_dbfs_hundredths: None,
                fade_milliseconds: Some(200),
            })
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(body["clips"], json!([]));
        assert_eq!(body["prepared_edit_plan"], serde_json::Value::Null);
        let skipped = body["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1, "{body}");
        assert_eq!(skipped[0]["clip"], 3);
        assert_eq!(skipped[0]["track"], 2);
        assert!(
            skipped[0]["reason"]
                .as_str()
                .unwrap()
                .contains("holds no whole 200 ms measurement window"),
            "the empty-plan branch still carries the per-clip evidence: {body}"
        );
        // Every track in the document is measured exactly once.
        assert_eq!(
            calls.lock().unwrap().clone(),
            vec![
                (MixSpectrumPoint::Track(TrackId(1)), 200, 200),
                (MixSpectrumPoint::Track(TrackId(2)), 200, 200),
            ],
        );
        assert_eq!(
            planned.content[0].as_text().unwrap().text,
            "nothing to propose: no clip head or tail window reads above -4000 hundredths dBFS with a fade still at zero; 1 clip(s) were skipped and nothing was prepared",
            "{planned:?}"
        );
    }

    /// AU4 §7 B12, rule 132: `fade_frames` is `ceil(fade_ms x fps / 1000)`
    /// with no floor under it, so a fade that rounds to zero frames proposes
    /// nothing and says why per clip.
    #[test]
    fn au4_plan_clip_fades_skips_a_fade_that_rounds_to_zero_frames() {
        let document = au4_ducking_document();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let analysis = NoopMedia {
            // Hot enough that a floored 1-frame fade would have been proposed.
            mix_window_levels: Some(au5_window_levels_double(Arc::clone(&calls), -300)),
            ..NoopMedia::default()
        };
        let service = au4_service(document, analysis);
        let planned = service
            .plan_clip_fades(&ClipFadesPlanArgs {
                tracks: Some(vec![TrackId(1)]),
                threshold_dbfs_hundredths: None,
                fade_milliseconds: Some(0),
            })
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(body["fade_frames"], 0);
        assert_eq!(body["clips"], json!([]));
        assert_eq!(body["prepared_edit_plan"], serde_json::Value::Null);
        let skipped = body["skipped"].as_array().unwrap();
        assert_eq!(skipped.len(), 1, "{body}");
        assert_eq!(skipped[0]["clip"], 1);
        assert_eq!(
            skipped[0]["reason"],
            "fade_milliseconds rounds to 0 frames at this fps"
        );
        assert_eq!(
            planned.content[0].as_text().unwrap().text,
            "nothing to propose; 1 clip(s) were skipped and nothing was prepared",
            "{planned:?}"
        );
        assert!(
            calls.lock().unwrap().is_empty(),
            "a zero-frame fade must not decode anything"
        );
    }

    /// AU4 §7 B13, rule 135: both Part B planner descriptions stay under the
    /// 1 KB budget and carry their load-bearing clause in the FIRST sentence.
    ///
    /// `get_capability` and `search_capabilities` publish only
    /// `first_sentence(description)`, so a clause in a second sentence reaches
    /// no agent on either compact surface. For ducking the two facts are that
    /// the plan REPLACES the music track's gain automation and that the
    /// measurement can come back null; for fades, that a non-zero fade is
    /// never overwritten and a short clip is skipped rather than failing the
    /// plan. The test pins the published summary, not the raw description.
    #[test]
    fn au4_part_b_planner_summaries_carry_the_load_bearing_clauses() {
        let tools = KinewrightMcp::tools().unwrap();
        let summary = |name: &str| {
            crate::runtime::capabilities(&tools)
                .into_iter()
                .find(|capability| capability.name == name)
                .unwrap_or_else(|| panic!("{name} is a capability"))
                .summary
        };
        for name in ["plan_audio_ducking", "plan_clip_fades"] {
            let description = tools
                .iter()
                .find(|tool| tool.name == name)
                .unwrap()
                .description
                .clone()
                .unwrap()
                .to_string();
            assert!(
                description.len() < 1_024,
                "{name} description is {} bytes",
                description.len()
            );
            assert!(
                summary(name).len() < description.len(),
                "{name} must carry more than its first sentence"
            );
        }

        let ducking = summary("plan_audio_ducking");
        assert!(ducking.contains("REPLACES"), "{ducking}");
        assert!(ducking.contains("parked fader"), "{ducking}");
        assert!(ducking.contains("replace is true"), "{ducking}");
        assert!(ducking.contains("measured as null"), "{ducking}");

        let fades = summary("plan_clip_fades");
        assert!(fades.contains("set_clip_audio only"), "{fades}");
        assert!(fades.contains("never overwriting a fade"), "{fades}");
        assert!(
            fades.contains("skipping any clip that holds no whole window"),
            "R80(iii)'s predicate, in the words an agent actually reads: a clip \
             longer than the window can still hold none of them: {fades}"
        );
        assert!(fades.contains("per-clip reason"), "{fades}");
    }

    /// MO1 R20: one video-track document holding a single `duration`-frame
    /// freeze clip carrying `effects`, with the asset `apply_batch`'s
    /// document validation requires.
    fn mo1_motion_document(duration: i64, effects: Vec<Effect>) -> Document {
        Document {
            investigator: None,
            imported_from: Vec::new(),
            catalog: kinewright_core::MediaCatalog::default(),
            audio_mix: kinewright_core::AudioMix::default(),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: ClipId(1),
                    asset: AssetId(1),
                    source_range: TimeCode::ZERO..TimeCode(duration),
                    content: ClipContent::Freeze(kinewright_core::FreezeFrame {
                        source_frame: TimeCode::ZERO,
                    }),
                    timeline_start: TimeCode::ZERO,
                    effects,
                    transition_in: None,
                    link: None,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                }],
            }],
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "fixture.mp4".into(),
                name: "fixture".into(),
                duration: TimeCode(duration),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::Video,
                resolution: Some((1920, 1080)),
                source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
                color_description: kinewright_core::ColorDescription::default(),
                assumed_from: None,
            }],
            markers: Vec::new(),
            fps: Rational::new(30, 1).unwrap(),
            resolution: (1920, 1080),
            duration: TimeCode(duration),
            color_context: kinewright_core::ColorContext::default(),
            lut_assets: Vec::new(),
        }
    }

    fn mo1_motion_request(preset: &str, replace: bool) -> CallToolRequestParams {
        CallToolRequestParams::new("plan_motion").with_arguments(
            json!({
                "expected_revision": 0,
                "clip_id": 1,
                "preset": preset,
                "replace": replace,
            })
            .as_object()
            .unwrap()
            .clone(),
        )
    }

    /// MO1 R20: the `plan_motion` description stays under the 1 KB M36
    /// budget and carries its load-bearing clauses in the FIRST sentence —
    /// the refusal rule and the budget — because the compact surfaces
    /// publish only the summary.
    #[test]
    fn mo1_plan_motion_summary_carries_the_load_bearing_clauses() {
        let tools = KinewrightMcp::tools().unwrap();
        let description = tools
            .iter()
            .find(|tool| tool.name == "plan_motion")
            .unwrap()
            .description
            .clone()
            .unwrap()
            .to_string();
        assert!(
            description.len() < 1_024,
            "plan_motion description is {} bytes",
            description.len()
        );
        let summary = crate::runtime::capabilities(&tools)
            .into_iter()
            .find(|capability| capability.name == "plan_motion")
            .unwrap_or_else(|| panic!("plan_motion is a capability"))
            .summary;
        assert!(
            summary.len() < description.len(),
            "plan_motion must carry more than its first sentence"
        );
        assert!(summary.contains("refused by name"), "{summary}");
        assert!(summary.contains("replace is true"), "{summary}");
        assert!(summary.contains("4 KiB"), "{summary}");
    }

    /// MO1 R20: the push-in golden through the real registry dispatch — exact
    /// operations, evidence-only markers, inside the byte budget, and the
    /// document untouched.
    #[test]
    fn mo1_plan_motion_push_in_golden_through_the_registry() {
        let service = au4_service(mo1_motion_document(60, Vec::new()), NoopMedia::default());
        let planned = service
            .call_blocking(mo1_motion_request("push_in", false))
            .unwrap();
        assert_eq!(planned.is_error, Some(false), "{planned:?}");
        let body = planned.structured_content.as_ref().unwrap();
        assert_eq!(body["applied"], json!(false));
        assert_eq!(body["evidence_only"], json!(true));
        assert_eq!(body["preset"], json!("push_in"));
        assert_eq!(body["target_effect_id"], json!(1));
        assert_eq!(body["created_new_effect"], json!(true));
        assert_eq!(body["key_counts"], json!({"scale_fine_hundredths": 2}));
        let operations = body["operations"].as_array().unwrap();
        assert_eq!(operations.len(), 2);
        assert_eq!(operations[0]["AddEffect"]["clip"], json!(1));
        assert_eq!(
            operations[0]["AddEffect"]["effect"]["parameters"]
                .as_object()
                .unwrap()
                .len(),
            11
        );
        let curve = &operations[1]["SetEffectKeyframes"];
        assert_eq!(curve["name"], json!("scale_fine_hundredths"));
        assert_eq!(
            curve["curve"]["keyframes"],
            json!([
                {"at": 0, "value": 10000, "interpolation": "ease_in_out"},
                {"at": 59, "value": 12000, "interpolation": "ease_in_out"},
            ]),
            "{curve}"
        );
        let text = planned.content[0].as_text().unwrap().text.clone();
        let bytes = text.len() + body.to_string().len();
        assert!(
            bytes < crate::motion::MOTION_RESPONSE_BUDGET_BYTES,
            "the served push_in renders {bytes} B against a 4 KiB budget"
        );
        let (revision, document) = service.snapshot().unwrap();
        assert_eq!(revision, TimelineRevision(0), "evidence-only plans nothing");
        assert!(document.tracks[0].clips[0].effects.is_empty());
    }

    /// MO1 R20: refusals surface typed through the registry — the curves
    /// refusal names its params and code, a stale revision conflicts.
    #[test]
    fn mo1_plan_motion_refusals_surface_typed_through_the_registry() {
        let mut effect = Effect {
            enabled: true,
            enabled_curve: None,
            id: EffectId(2),
            name: "transform".to_owned(),
            parameters: BTreeMap::from([("scale_percent".to_owned(), ParamValue::Integer(100))]),
            keyframes: BTreeMap::new(),
        };
        effect.keyframes.insert(
            "scale_fine_hundredths".to_owned(),
            AutomationCurve {
                keyframes: vec![Keyframe {
                    at: TimeCode::ZERO,
                    value: 11_000,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
            },
        );
        let service = au4_service(mo1_motion_document(60, vec![effect]), NoopMedia::default());
        let refused = service
            .call_blocking(mo1_motion_request("push_in", false))
            .unwrap();
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        let body = refused.structured_content.as_ref().unwrap();
        assert_eq!(body["code"], json!("motion_curves_exist"));
        assert_eq!(body["applied"], json!(false));
        let rebuilt = service
            .call_blocking(mo1_motion_request("push_in", true))
            .unwrap();
        assert_eq!(rebuilt.is_error, Some(false), "{rebuilt:?}");

        let stale = CallToolRequestParams::new("plan_motion").with_arguments(
            json!({
                "expected_revision": 3,
                "clip_id": 1,
                "preset": "push_in",
            })
            .as_object()
            .unwrap()
            .clone(),
        );
        let conflicted = service.call_blocking(stale).unwrap();
        assert_eq!(conflicted.is_error, Some(true), "{conflicted:?}");
    }

    // ---- IN2 §9.1 items 24-31 and 34: the investigator server ----

    /// The live revision an investigator branch is seeded at in these tests.
    ///
    /// Deliberately not zero, so a `base_revision` that came from the branch's
    /// own counter rather than from the seed would be visible.
    const IN2_BASE_REVISION: TimelineRevision = TimelineRevision(41);

    /// An investigator server: a branch core spawned at [`IN2_BASE_REVISION`],
    /// the project's shared incident log carrying one `Investigating`
    /// incident, the nine-name denylist, and a broker stamped with that
    /// incident (IN2 §3.3 rule 13).
    fn in2_investigator_service() -> (KinewrightMcp, IncidentLogHandle, IncidentId) {
        let (live, playback, analysis) = fixture();
        let Event::QueryResult(QueryResult::Document(document)) =
            live.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("the fixture core answers a document query");
        };
        let branch = Core::for_test_at_revision((*document).clone(), IN2_BASE_REVISION).unwrap();
        let incidents: IncidentLogHandle =
            Arc::new(RwLock::new(IncidentLog::with_start(Instant::now(), None)));
        let id = {
            let mut log = incidents.write().unwrap();
            let Observed::Opened(id) = log.observe(in1b_worst_observation(
                kinewright_core::INVESTIGATOR_ALLOWLIST[0],
                IncidentSubject::Project,
                &in1b_worst_probe(),
            )) else {
                panic!("a fresh log must open the first allowlisted code");
            };
            assert!(log.begin_investigation(id));
            id
        };
        let service = KinewrightMcp::configured(
            branch,
            playback,
            analysis,
            None,
            ConfirmationBroker::for_incident(INVESTIGATOR_BROKER_TIMEOUT, id),
            false,
            Arc::new(RwLock::new(None)),
            Arc::clone(&incidents),
        )
        .with_capability_denylist(&INVESTIGATOR_CAPABILITY_DENYLIST)
        .with_investigator_context(Some(InvestigatorSessionContext {
            incident: id,
            base_revision: IN2_BASE_REVISION,
        }));
        (service, incidents, id)
    }

    /// Commit one edit plan on the branch, the way a session does.
    fn in2_commit(service: &KinewrightMcp, operations: &serde_json::Value) {
        let (revision, _) = service.snapshot().unwrap();
        let prepared = service
            .call_blocking(
                CallToolRequestParams::new("prepare_edit_plan").with_arguments(
                    json!({"expected_revision": revision, "operations": operations})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
        let plan_id = prepared.structured_content.unwrap()["plan_id"]
            .as_u64()
            .expect("a prepared plan id");
        let committed = service
            .call_blocking(
                CallToolRequestParams::new("commit_edit_plan").with_arguments(
                    json!({"plan_id": plan_id, "expected_revision": revision})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(committed.is_error, Some(false), "{committed:?}");
    }

    fn in2_propose(service: &KinewrightMcp, arguments: &serde_json::Value) -> CallToolResult {
        service
            .call_blocking(
                CallToolRequestParams::new("propose_fix")
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
            .unwrap()
    }

    fn in2_refusal_code(result: &CallToolResult) -> String {
        assert_eq!(result.is_error, Some(true), "{result:?}");
        result.structured_content.as_ref().unwrap()["code"]
            .as_str()
            .expect("every refusal carries a code")
            .to_owned()
    }

    /// IN2 §9.1 item 24, §4.1 rule 4 and §4.2 rule 8: `propose_fix` records the
    /// **branch's own** operations and returns without blocking.
    ///
    /// The branch is the proposal: two commits on the branch produce a
    /// two-operation proposal whose `operations` are exactly
    /// the leased applied-delta query, whose `base_revision` is the live revision
    /// `spawn_at` seeded the branch at — **not** the branch's own counter,
    /// which two commits have already moved — and which leaves the incident
    /// still `Investigating`, because the application resolves incidents and
    /// no MCP handler blocks on a person.
    #[test]
    fn in2_propose_fix_records_the_branchs_operations_and_returns_without_blocking() {
        let (service, incidents, id) = in2_investigator_service();
        in2_commit(
            &service,
            &json!([{"op": "split_clip", "clip": 1, "at": 20}]),
        );
        in2_commit(
            &service,
            &json!([{"op": "split_clip", "clip": 1, "at": 10}]),
        );
        let (branch_revision, _) = service.snapshot().unwrap();
        assert!(
            branch_revision > IN2_BASE_REVISION,
            "two commits moved the branch's own counter"
        );

        let started = Instant::now();
        let result = in2_propose(
            &service,
            &json!({"incident_id": id.0, "explanation": "split the clip where the take changes"}),
        );
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "propose_fix never blocks on a person"
        );
        assert_eq!(result.is_error, Some(false), "{result:?}");
        let body = result.structured_content.unwrap();
        assert_eq!(body["operation_count"], 2);
        assert_eq!(body["base_revision"], IN2_BASE_REVISION.0);

        let applied = service.applied_branch_operations().unwrap();
        let log = incidents.read().unwrap();
        let incident = log.get(id).unwrap();
        let proposal = incident.proposal.as_ref().expect("a recorded proposal");
        assert_eq!(proposal.operations, *applied);
        assert_eq!(proposal.operation_count, 2);
        assert_eq!(proposal.base_revision, IN2_BASE_REVISION);
        assert!(!proposal.stale);
        assert_eq!(
            proposal.explanation,
            "split the clip where the take changes"
        );
        assert!(
            proposal.summary.contains("split_clip"),
            "one line per operation: {}",
            proposal.summary
        );
        assert_eq!(
            incident.state,
            IncidentState::Investigating,
            "propose_fix does not resolve the incident or change its state"
        );
        assert_eq!(incident.telemetry.tool_calls, 1);
    }

    /// IN2 §9.1 item 25, §4.1 rule 6 and §9 clause 9: **six** named refusals.
    ///
    /// Three of them are core's own `RecordProposalError` variants mapped
    /// one-to-one (erratum A-R7); the cap, the empty refusal and the
    /// destructive check are the handler's, run over the branch's applied list
    /// before anything is recorded.
    #[test]
    fn in2_propose_fix_refuses_each_of_its_six_codes() {
        let mut codes = Vec::new();

        // 3 — `proposal_empty`: a branch with nothing applied.
        let (service, _incidents, id) = in2_investigator_service();
        codes.push(in2_refusal_code(&in2_propose(
            &service,
            &json!({"incident_id": id.0, "explanation": "nothing yet"}),
        )));

        // 1 — `incident_not_found`: an id no log holds.
        let not_found = in2_propose(
            &service,
            &json!({"incident_id": u64::MAX, "explanation": "who?"}),
        );
        // N5/G3: the one rule-1c message assertion — the code pin above
        // cannot see a same-length text revert.
        assert_eq!(
            not_found.content[0].as_text().unwrap().text.as_str(),
            "propose_fix rejected: no incident 18446744073709551615 is open or resolved for this project"
        );
        codes.push(in2_refusal_code(&not_found));

        // 4 — `proposal_too_large`: nine operations on the branch.
        for at in 1..=(INVESTIGATOR_MAX_PROPOSAL_OPERATIONS + 1) {
            let at = i64::try_from(at).unwrap();
            in2_commit(
                &service,
                &json!([{
                    "op": "add_marker",
                    "marker": {"id": at, "position": at, "label": "x", "color_token": 0},
                }]),
            );
        }
        codes.push(in2_refusal_code(&in2_propose(
            &service,
            &json!({"incident_id": id.0, "explanation": "too much"}),
        )));

        // 6 — `proposal_already_recorded`: a live proposal is not replaced.
        let (service, incidents, id) = in2_investigator_service();
        in2_commit(
            &service,
            &json!([{"op": "split_clip", "clip": 1, "at": 20}]),
        );
        assert_eq!(
            in2_propose(
                &service,
                &json!({"incident_id": id.0, "explanation": "the first proposal"}),
            )
            .is_error,
            Some(false)
        );
        codes.push(in2_refusal_code(&in2_propose(
            &service,
            &json!({"incident_id": id.0, "explanation": "the second proposal"}),
        )));

        // 2 — `incident_not_investigating`: the person got there first.
        incidents
            .write()
            .unwrap()
            .resolve(id, IncidentOutcome::Rejected);
        codes.push(in2_refusal_code(&in2_propose(
            &service,
            &json!({"incident_id": id.0, "explanation": "too late"}),
        )));

        // 5 — `proposal_destructive`: the second net behind the broker.
        let (service, _incidents, id) = in2_investigator_service();
        let (revision, _) = service.snapshot().unwrap();
        assert!(matches!(
            service
                .core
                .request(Command::DoBatchIfRevision {
                    expected: revision,
                    operations: vec![
                        Operation::UpsertBin {
                            bin: kinewright_core::MediaBin {
                                id: kinewright_core::BinId(1),
                                name: "dailies".to_owned(),
                                parent: None,
                                assets: Vec::new(),
                            },
                        },
                        Operation::RemoveBin {
                            bin: kinewright_core::BinId(1),
                        },
                    ],
                })
                .unwrap(),
            Event::DocumentChanged { .. }
        ));
        codes.push(in2_refusal_code(&in2_propose(
            &service,
            &json!({"incident_id": id.0, "explanation": "remove the bin"}),
        )));

        codes.sort();
        assert_eq!(
            codes,
            [
                "incident_not_found",
                "incident_not_investigating",
                "proposal_already_recorded",
                "proposal_destructive",
                "proposal_empty",
                "proposal_too_large",
            ],
            "the six refusal codes of IN2 §4.1 rule 6"
        );
    }

    /// IN2 §9.1 item 26, §6 rule 3 and §9 clause 3: a destructive branch is
    /// refused **before anything is recorded**.
    ///
    /// Script S7. The refusal names the offending variant by its capability
    /// name, which is what the application puts on telemetry when it returns
    /// the incident to `Open`.
    ///
    /// **The branch is built with a direct `Command::DoBatchIfRevision` on
    /// purpose.** The ordinary `prepare_edit_plan`/`commit_edit_plan` path for
    /// a `RemoveBin` reaches the broker, which is
    /// `in2_a_remove_bin_plan_raises_exactly_one_stamped_request`'s business;
    /// routing this test through it would buy nothing and cost a five-second
    /// broker timeout. What this test is about is the **second net**: check
    /// (ii) at `propose_fix`, over whatever the branch happens to hold.
    #[test]
    fn in2_a_destructive_branch_is_refused_before_anything_is_recorded() {
        let (service, incidents, id) = in2_investigator_service();
        let (revision, _) = service.snapshot().unwrap();
        assert!(matches!(
            service
                .core
                .request(Command::DoBatchIfRevision {
                    expected: revision,
                    operations: vec![
                        Operation::UpsertBin {
                            bin: kinewright_core::MediaBin {
                                id: kinewright_core::BinId(1),
                                name: "dailies".to_owned(),
                                parent: None,
                                assets: Vec::new(),
                            },
                        },
                        Operation::RemoveBin {
                            bin: kinewright_core::BinId(1),
                        },
                    ],
                })
                .unwrap(),
            Event::DocumentChanged { .. }
        ));
        let result = in2_propose(
            &service,
            &json!({"incident_id": id.0, "explanation": "remove the bin"}),
        );
        assert_eq!(in2_refusal_code(&result), "proposal_destructive");
        assert_eq!(
            result.structured_content.as_ref().unwrap()["observed"],
            "remove_bin",
            "the refusal names the offending variant"
        );
        let log = incidents.read().unwrap();
        let incident = log.get(id).unwrap();
        assert!(
            incident.proposal.is_none(),
            "nothing is recorded when check (ii) fires"
        );
        assert_eq!(incident.state, IncidentState::Investigating);
        assert_eq!(incident.telemetry.tool_calls, 0);
    }

    /// IN2 §9.1 item 27, §6 rule 2 and §9 clause 10: the denylist refuses
    /// **nine** capabilities through `invoke_capability`, and the same nine
    /// succeed on a server with an empty denylist.
    ///
    /// The test runs in both directions: every denied name exists in
    /// `INSPECTOR_TOOL_NAMES`, so a rename cannot silently empty the list, and
    /// every capability the §6 rule 2 inventory marks **yes** is on the list,
    /// so a capability added to the inventory cannot be forgotten.
    #[test]
    // Nine capabilities x two servers x two directions, plus the
    // source read of the inventory: splitting it would put the nine
    // refusals and the list they are taken from in different functions,
    // which is the drift this test exists to catch.
    #[allow(clippy::too_many_lines)]
    fn in2_the_denylist_refuses_nine_capabilities_through_invoke_capability() {
        let (denied_service, _incidents, _id) = in2_investigator_service();
        let (core, playback, analysis) = fixture();
        let open_service =
            KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());

        // One set of arguments per denied capability that the ordinary
        // server's own decoder accepts, so the second direction really does
        // reach the capability rather than stopping at its schema.
        let arguments = |name: &str| match name {
            "clear_media_cache" => json!({"family": "preview_memory"}),
            "import_lut_asset" => {
                json!({"expected_revision": 0, "path": "/nonexistent/look.cube"})
            }
            "convert_legacy_look" => {
                json!({"expected_revision": 0, "clip_id": 1, "effect_id": 1})
            }
            "capture_room_tone" => json!({
                "expected_revision": 0,
                "asset_id": 1,
                "source_start_frame": 0,
                "source_end_frame": 1,
            }),
            "queue_export" => json!({
                "expected_revision": 0,
                "output_path": "/nonexistent/out.mp4",
                "profile": "youtube1080p",
            }),
            "resolve_incident" => {
                json!({"incident_id": 1, "expected_revision": 0, "outcome": "explained"})
            }
            "cancel_export" => json!({"job_id": 1}),
            "cancel_analysis" => json!({"asset_id": 1, "kind": "transcript"}),
            "request_analysis" => json!({"asset_id": 1, "kinds": ["transcript"]}),
            other => panic!("{other} needs arguments the ordinary server accepts"),
        };

        let mut refused = 0_usize;
        for name in INVESTIGATOR_CAPABILITY_DENYLIST {
            assert!(
                crate::schema::INSPECTOR_TOOL_NAMES.contains(&name),
                "{name} must exist in the registry, or the denylist is silently empty"
            );
            assert!(
                is_invocable_capability(name),
                "{name} would be refused by the dispatcher anyway, and needs no denylist entry"
            );
            let invoke = |service: &KinewrightMcp| {
                service
                    .call_blocking(
                        CallToolRequestParams::new("invoke_capability").with_arguments(
                            json!({"name": name, "arguments": arguments(name)})
                                .as_object()
                                .unwrap()
                                .clone(),
                        ),
                    )
                    .unwrap()
            };
            let denied = invoke(&denied_service);
            assert_eq!(denied.is_error, Some(true), "{name}: {denied:?}");
            let text = denied.content[0].as_text().unwrap().text.clone();
            assert!(
                text.contains(name) && text.contains("investigator session"),
                "{name}: {text}"
            );
            refused += 1;

            // The same call on a server with an empty denylist reaches the
            // capability: whatever it answers, it is not this refusal.
            let open = invoke(&open_service);
            let open_text = open
                .content
                .first()
                .and_then(|content| content.as_text().map(|text| text.text.clone()))
                .unwrap_or_default();
            assert!(
                !open_text.contains("investigator session"),
                "{name} must not be denied on an ordinary server: {open_text}"
            );
        }
        assert_eq!(refused, 9, "IN2 §6 rule 2's nine");

        // **Erratum D-R65**: the denylist is checked at the chokepoint, before
        // the capability's own `decode_args`. A denied name called with
        // arguments its schema would reject must still answer the denylist
        // refusal, never a decode error — otherwise the refusal would be a
        // property of the arguments rather than of the session.
        let invalid = denied_service
            .call_blocking(
                CallToolRequestParams::new("invoke_capability").with_arguments(
                    json!({"name": "clear_media_cache", "arguments": {"not_a_field": true}})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .expect("the denylist answers before decode_args, so this is not an McpError");
        assert_eq!(invalid.is_error, Some(true));
        let invalid_text = invalid.content[0].as_text().unwrap().text.clone();
        assert!(
            invalid_text.contains("clear_media_cache")
                && invalid_text.contains("investigator session"),
            "refused before argument decoding: {invalid_text}"
        );
        assert!(
            !invalid_text.contains("missing field"),
            "a decode error would mean the denylist ran too late: {invalid_text}"
        );
        // The same arguments on an ordinary server **do** reach the decoder,
        // which is what makes the assertion above discriminating.
        assert!(
            open_service
                .call_blocking(
                    CallToolRequestParams::new("invoke_capability").with_arguments(
                        json!({"name": "clear_media_cache", "arguments": {"not_a_field": true}})
                            .as_object()
                            .unwrap()
                            .clone(),
                    ),
                )
                .is_err(),
            "an ordinary server reaches clear_media_cache's own schema"
        );

        // **The other direction, read out of the inventory rather than
        // re-typed** (N2.5/B9, reviewers' S2). A hand-written copy of the const
        // pins nothing: a capability added to the inventory table and forgotten
        // in the list would change nothing a copy can see. This parses the
        // `**yes**` rows out of the doc comment that sits immediately above
        // `INVESTIGATOR_CAPABILITY_DENYLIST` in this very file, CRLF-normalised
        // for the Windows lane.
        let source = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/server.rs"))
            .expect("this crate's own source is readable")
            .replace("\r\n", "\n");
        let declaration = source
            .find("pub const INVESTIGATOR_CAPABILITY_DENYLIST")
            .expect("the const is declared in this file");
        let doc_block = source[..declaration]
            .lines()
            .rev()
            .take_while(|line| line.trim_start().starts_with("///"))
            .collect::<Vec<_>>();
        assert!(
            doc_block.len() > 20,
            "the inventory must be the const's own doc comment, not another item's: {} lines",
            doc_block.len()
        );
        let mut inventory = doc_block
            .iter()
            .filter(|line| line.trim_start().starts_with("/// | ") && line.contains("**yes**"))
            .map(|line| {
                line.split('`')
                    .nth(1)
                    .unwrap_or_else(|| panic!("an inventory row names a capability: {line}"))
                    .to_owned()
            })
            .collect::<Vec<_>>();
        inventory.sort();
        assert_eq!(
            inventory.len(),
            9,
            "the inventory's **yes** rows, parsed from the doc comment: {inventory:?}"
        );
        let mut declared = INVESTIGATOR_CAPABILITY_DENYLIST
            .iter()
            .map(|name| (*name).to_owned())
            .collect::<Vec<_>>();
        declared.sort();
        assert_eq!(
            inventory, declared,
            "every capability the inventory marks yes is on the list, and nothing else is"
        );
    }

    /// IN2 §9.1 item 28, §6 rule 5 and §9 clause 12: the broker gate covers
    /// **all seven** destructive variants.
    ///
    /// Four of the seven passed ungated before this and destroyed a bin, a
    /// string-out, a sync group or a bus with no confirmation at all. The four
    /// new sentences are pinned verbatim; the three existing ones are
    /// unchanged, including `RemoveTrack`'s empty-track `None`.
    #[test]
    fn in2_the_broker_gate_covers_all_seven_destructive_variants() {
        let (core, _playback, _analysis) = fixture();
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("the fixture core answers a document query");
        };
        let describe =
            |operation: &Operation| KinewrightMcp::confirmation_description(&document, operation);

        assert_eq!(
            describe(&Operation::DeleteClip { clip: ClipId(1) }).unwrap(),
            "The agent wants to delete clip 1. This edit can be undone."
        );
        assert_eq!(
            describe(&Operation::RippleDeleteClip { clip: ClipId(1) }).unwrap(),
            "The agent wants to delete clip 1. This edit can be undone."
        );
        assert_eq!(
            describe(&Operation::RemoveTrack { track: TrackId(1) }).unwrap(),
            "The agent wants to remove track 1 and its 1 clip(s). This edit can be undone."
        );
        assert_eq!(
            describe(&Operation::RemoveBin {
                bin: kinewright_core::BinId(3)
            })
            .unwrap(),
            "The agent wants to remove bin 3 and unfile its assets. This edit can be undone."
        );
        assert_eq!(
            describe(&Operation::RemoveStringOut {
                string_out: kinewright_core::StringOutId(4)
            })
            .unwrap(),
            "The agent wants to remove string-out 4. This edit can be undone."
        );
        assert_eq!(
            describe(&Operation::RemoveSyncGroup {
                sync_group: SyncGroupId(5)
            })
            .unwrap(),
            "The agent wants to remove sync group 5. This edit can be undone."
        );
        assert_eq!(
            describe(&Operation::RemoveAudioBus { bus: AudioBusId(6) }).unwrap(),
            "The agent wants to remove audio bus 6 and its routing. This edit can be undone."
        );

        // An empty track still returns `None`, and is still not one of the five
        // decided sites: the gate asks about destruction, not about the
        // variant's name.
        let mut empty = (*document).clone();
        empty.tracks[0].clips.clear();
        assert_eq!(
            KinewrightMcp::confirmation_description(
                &empty,
                &Operation::RemoveTrack { track: TrackId(1) }
            ),
            None
        );

        // At least three non-destructive variants stay ungated.
        for operation in [
            Operation::SplitClip {
                clip: ClipId(1),
                at: TimeCode(10),
            },
            Operation::SetClipAudio {
                clip: ClipId(1),
                gain_tenth_db: 0,
                fade_in_frames: TimeCode::ZERO,
                fade_out_frames: TimeCode::ZERO,
            },
            Operation::AddMarker {
                marker: Marker {
                    id: MarkerId(1),
                    position: TimeCode(1),
                    label: "x".to_owned(),
                    color_token: 0,
                },
            },
        ] {
            assert_eq!(describe(&operation), None, "{operation:?}");
            assert!(!crate::runtime::is_destructive_operation(&operation));
        }

        // The predicate and the gate read one list.
        for operation in [
            Operation::DeleteClip { clip: ClipId(1) },
            Operation::RippleDeleteClip { clip: ClipId(1) },
            Operation::RemoveTrack { track: TrackId(1) },
            Operation::RemoveBin {
                bin: kinewright_core::BinId(3),
            },
            Operation::RemoveStringOut {
                string_out: kinewright_core::StringOutId(4),
            },
            Operation::RemoveSyncGroup {
                sync_group: SyncGroupId(5),
            },
            Operation::RemoveAudioBus { bus: AudioBusId(6) },
        ] {
            assert!(crate::runtime::is_destructive_operation(&operation));
        }
    }

    /// IN2 §9.1 item 29 and §6 rule 6: the pinned plan sentence is unchanged
    /// and the bin-only sentence is pinned **as written**.
    ///
    /// The clip-and-track clause is always emitted, so a plan that removes only
    /// a bin reads slightly woodenly and always reads the same way. A second
    /// sentence shape would make the pinned sentence one of two branches.
    #[test]
    fn in2_the_plan_confirmation_sentence_is_unchanged_and_the_bin_only_sentence_is_pinned() {
        let (core, _playback, _analysis) = fixture();
        let Event::QueryResult(QueryResult::Document(document)) =
            core.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("the fixture core answers a document query");
        };

        // The one pinned description string in `crates/`, unmoved.
        assert_eq!(
            plan_confirmation_description(
                &document,
                &[Operation::RemoveTrack { track: TrackId(1) }]
            )
            .unwrap(),
            "Plan removes 1 clip and 1 track - approve?"
        );

        let mut with_bin = (*document).clone();
        with_bin.catalog.bins.push(kinewright_core::MediaBin {
            id: kinewright_core::BinId(1),
            name: "dailies".to_owned(),
            parent: None,
            assets: Vec::new(),
        });
        assert_eq!(
            plan_confirmation_description(
                &with_bin,
                &[Operation::RemoveBin {
                    bin: kinewright_core::BinId(1)
                }]
            )
            .unwrap(),
            "Plan removes 0 clips and 0 tracks, and 1 bin - approve?"
        );

        // A plan that destroys nothing still raises nothing.
        assert_eq!(
            plan_confirmation_description(
                &document,
                &[Operation::SplitClip {
                    clip: ClipId(1),
                    at: TimeCode(10)
                }]
            ),
            None
        );
    }

    /// IN2 §9.1 item 30, §6 rule 5 and critic S6: every one of the seven
    /// destructive variants' tools advertises `destructiveHint: true`, and the
    /// registry's count of them is **15**.
    ///
    /// Widening the gate without the annotation would create a fourth
    /// disagreeing population: a tool that raises a confirmation while
    /// advertising `destructiveHint: false`.
    #[test]
    fn in2_the_seven_destructive_variants_all_advertise_the_hint() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        for operation in [
            Operation::DeleteClip { clip: ClipId(1) },
            Operation::RippleDeleteClip { clip: ClipId(1) },
            Operation::RemoveTrack { track: TrackId(1) },
            Operation::RemoveBin {
                bin: kinewright_core::BinId(1),
            },
            Operation::RemoveStringOut {
                string_out: kinewright_core::StringOutId(1),
            },
            Operation::RemoveSyncGroup {
                sync_group: SyncGroupId(1),
            },
            Operation::RemoveAudioBus { bus: AudioBusId(1) },
        ] {
            let name = operation_tool_name(&operation);
            let tool = registry
                .iter()
                .find(|tool| tool.name == name)
                .unwrap_or_else(|| panic!("{name} must be registered"));
            assert_eq!(
                tool.annotations.as_ref().unwrap().destructive_hint,
                Some(true),
                "{name} raises a confirmation and must advertise the hint"
            );
        }
        assert_eq!(
            registry
                .iter()
                .filter(|tool| tool
                    .annotations
                    .as_ref()
                    .is_some_and(|annotations| annotations.destructive_hint == Some(true)))
                .count(),
            16,
            "M5 cut_dialogue adds one destructiveHint to the 15 existing destructive tools"
        );
    }

    /// IN2 §9.1 item 31, §4.6 rule 25 and §9 clause 14: a request from an
    /// investigator broker carries its incident, and a chat-panel one carries
    /// `None`.
    ///
    /// The broker stamps it, so none of the six `confirm(` sites changes and
    /// none of the 97 test constructions of `ConfirmationBroker` moves.
    #[test]
    fn in2_a_request_from_an_investigator_broker_carries_its_incident() {
        let incident = IncidentId(12);
        for (broker, expected) in [
            (
                ConfirmationBroker::for_incident(INVESTIGATOR_BROKER_TIMEOUT, incident),
                Some(incident),
            ),
            (
                ConfirmationBroker::with_timeout(Duration::from_millis(200)),
                None,
            ),
        ] {
            assert_eq!(broker.incident(), expected);
            let raising = broker.clone();
            let raised = std::thread::spawn(move || {
                raising.confirm("apply_edit_plan", "remove a bin?".to_owned())
            });
            let mut requests = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(2);
            while requests.is_empty() && Instant::now() < deadline {
                requests = broker.pending_requests();
            }
            assert_eq!(requests.len(), 1, "{expected:?}");
            assert_eq!(requests[0].incident, expected);
            assert_eq!(requests[0].tool_name, "apply_edit_plan");
            broker.reject(requests[0].id, "no");
            assert_eq!(raised.join().unwrap(), Err("no".to_owned()));
        }
    }

    /// IN2 §9.1 item 34, §6.4 rule 11 and §9 clause 19: the registry grows by
    /// exactly one capability, and `propose_fix` is registered directly after
    /// `resolve_incident`.
    ///
    /// The three **counts** are pinned hard. The three **byte** figures are
    /// pinned in
    /// `served_surface_is_small_and_keeps_the_internal_registry_discoverable`
    /// with their decomposition, because they are a function of description
    /// text this contract deliberately does not fix.
    ///
    /// MO1 A4a (R15/R16) grows the generated mutators by two
    /// (`upsert_effect_keyframe`, `remove_effect_keyframe`): counts `143 /
    /// 56 / 87`. A4b (R17/R18) adds three more (`set_effect_enabled`,
    /// `set_clip_enabled`, `set_clip_enabled_curve`): counts `146 / 59 /
    /// 87`. A4c (R19) adds the last one (`copy_clip_attributes`): counts
    /// `147 / 60 / 87`. Part C (R20) adds one inspector planner
    /// (`plan_motion`): counts `148 / 60 / 88`. All are registry-only —
    /// served tools come from the compact authority, which MO1 does not
    /// touch. MO2 A3 (R8) generates four more mutators
    /// (`set_clip_blend_mode`, `add_adjustment_clip`, `add_solid_clip`,
    /// `set_solid_color`), registry-only the same way: counts `152 / 64 / 88`.
    /// MO2 Part B added `preview_solo`. IX1 adds two more inspectors for `155 / 64 / 91`.
    #[test]
    fn in2_the_registry_grows_by_one_capability() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        assert_eq!(crate::schema::capability_tool_names().unwrap().len(), 156);
        assert_eq!(crate::schema::INSPECTOR_TOOL_NAMES.len(), 90);
        assert_eq!(operation_tools().unwrap().len(), 64);
        let generated = operation_tools().unwrap();
        for name in [
            "upsert_effect_keyframe",
            "remove_effect_keyframe",
            "set_effect_enabled",
            "set_clip_enabled",
            "set_clip_enabled_curve",
            "copy_clip_attributes",
            "set_clip_blend_mode",
            "add_adjustment_clip",
            "add_solid_clip",
            "set_solid_color",
        ] {
            assert!(
                generated.iter().any(|tool| tool.tool.name == name),
                "{name} is a generated mutator"
            );
            assert!(!crate::runtime::COMPACT_TOOL_NAMES.contains(&name));
        }

        let names = crate::schema::INSPECTOR_TOOL_NAMES;
        let resolve = names
            .iter()
            .position(|name| *name == "resolve_incident")
            .unwrap();
        assert_eq!(names.get(resolve + 1), Some(&"propose_fix"));

        // Registry-only: invocable through the dispatcher, never served.
        assert!(is_invocable_capability("propose_fix"));
        assert!(!crate::runtime::COMPACT_TOOL_NAMES.contains(&"propose_fix"));
        let tool = registry
            .iter()
            .find(|tool| tool.name == "propose_fix")
            .expect("propose_fix must be registered");
        let annotations = tool.annotations.as_ref().unwrap();
        assert_eq!(annotations.read_only_hint, Some(false));
        assert_eq!(annotations.destructive_hint, Some(false));
        assert_eq!(annotations.idempotent_hint, Some(false));
        assert_eq!(annotations.open_world_hint, Some(false));
        assert_eq!(
            capabilities(&registry)
                .iter()
                .find(|capability| capability.name == "propose_fix")
                .unwrap()
                .kind,
            CapabilityKind::Action,
            "no CAPABILITY_KIND_OVERRIDES entry is needed"
        );

        // A direct call is refused: the capability is reached only through
        // `invoke_capability`.
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let direct = service
            .call_exposed_blocking(
                CallToolRequestParams::new("propose_fix").with_arguments(
                    json!({"incident_id": 1, "explanation": "x"})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
            )
            .unwrap();
        assert_eq!(direct.is_error, Some(true));
        assert!(
            direct.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("internal capability")
        );
    }

    /// IN2 §3.3 rule 19 and §6 rule 1: `INVESTIGATOR_TOOL_NAMES` is a strict
    /// six-name subset of the served surface, and it drops `discard_edit_plan`.
    #[test]
    fn in2_the_investigator_tool_allowlist_is_a_strict_subset_of_the_served_surface() {
        assert_eq!(crate::runtime::INVESTIGATOR_TOOL_NAMES.len(), 6);
        for name in crate::runtime::INVESTIGATOR_TOOL_NAMES {
            assert!(
                crate::runtime::COMPACT_TOOL_NAMES.contains(&name),
                "{name} must be served at all"
            );
        }
        assert!(
            !crate::runtime::INVESTIGATOR_TOOL_NAMES.contains(&"discard_edit_plan"),
            "nothing in a session's path needs it, and a smaller surface is a smaller surface"
        );
        // The two carriers stay: without them a session cannot dispatch a
        // capability or commit a branch plan, and so cannot build a proposal.
        for carrier in ["invoke_capability", "commit_edit_plan"] {
            assert!(crate::runtime::INVESTIGATOR_TOOL_NAMES.contains(&carrier));
        }
    }

    /// An `Export` double for the one constructor that requires one.
    ///
    /// `queue_export` is on the denylist, so an investigator session can never
    /// reach it; the exporter exists only because
    /// [`McpServer::start_investigator_session`] takes the project's own, and
    /// a test that passed a different one would not be testing the wiring.
    struct NoopExporter;

    impl kinewright_core::Export for NoopExporter {
        fn export(
            &self,
            _out: &Path,
            _settings: kinewright_core::ExportSettings,
            _progress: kinewright_core::ProgressSink,
        ) -> Result<(), MediaError> {
            Err(MediaError::NotImplemented)
        }
    }

    /// One branch core seeded at [`IN2_BASE_REVISION`], one shared log holding
    /// one `Investigating` incident, and the context that names both.
    fn in2_investigator_parts() -> (
        Core,
        Arc<dyn Playback>,
        Arc<dyn Analysis>,
        IncidentLogHandle,
        IncidentId,
    ) {
        let (live, playback, analysis) = fixture();
        let Event::QueryResult(QueryResult::Document(document)) =
            live.request(Command::Query(Query::Document)).unwrap()
        else {
            panic!("the fixture core answers a document query");
        };
        let branch = Core::for_test_at_revision((*document).clone(), IN2_BASE_REVISION).unwrap();
        let incidents: IncidentLogHandle =
            Arc::new(RwLock::new(IncidentLog::with_start(Instant::now(), None)));
        let id = {
            let mut log = incidents.write().unwrap();
            let Observed::Opened(id) = log.observe(in1b_worst_observation(
                kinewright_core::INVESTIGATOR_ALLOWLIST[0],
                IncidentSubject::Project,
                &in1b_worst_probe(),
            )) else {
                panic!("a fresh log must open the first allowlisted code");
            };
            assert!(log.begin_investigation(id));
            id
        };
        (branch, playback, analysis, incidents, id)
    }

    /// IN2 §9.1 items 24–27 and §3.3 rule 13, through the **real** eighth
    /// constructor (reviewers' S4).
    ///
    /// Every other investigator test builds the handler in process with
    /// `KinewrightMcp::configured(…).with_capability_denylist(…)
    /// .with_investigator_context(…)`, which re-implements by hand exactly the
    /// wiring `start_investigator_session` is responsible for: if the
    /// constructor dropped the denylist, or built a `ConfirmationBroker::default()`
    /// instead of `for_incident`, or passed `None` for the worker count, the
    /// whole suite would still pass. This test drives the constructor's own
    /// server over loopback with a `ScriptedDriver` session and the pump, and
    /// asserts the four things the constructor is for: the endpoint serves,
    /// the denylist refuses, the broker is stamped, and `propose_fix` records
    /// against the shared log at the seeded `base_revision`.
    ///
    /// **What it does not assert, and why.** The runtime really is built with
    /// [`INVESTIGATOR_WORKER_THREADS`], but a worker count is a thread-count
    /// measurement (§10 figure 5) and not a `cargo test` assertion — the
    /// process runs many servers in parallel. What a bounded runtime risks is
    /// **liveness**, and that is what four real round trips through it prove.
    ///
    /// H0 via lead ruling §8.1b: the investigator constructor's own server
    /// serves exactly `INVESTIGATOR_TOOL_NAMES` from `list_tools` over
    /// loopback, while the static served surface — the one the chat server
    /// and every registry pin measure — still serves seven.
    #[test]
    fn in2_the_investigator_server_serves_exactly_the_six_session_tools() {
        use rmcp::ServiceExt as _;
        use rmcp::transport::StreamableHttpClientTransport;

        let (branch, playback, analysis, incidents, id) = in2_investigator_parts();
        let server = McpServer::start_investigator_session(
            branch,
            playback,
            analysis,
            Arc::new(NoopExporter),
            Arc::new(RwLock::new(None)),
            Arc::clone(&incidents),
            &INVESTIGATOR_CAPABILITY_DENYLIST,
            INVESTIGATOR_WORKER_THREADS,
            InvestigatorSessionContext {
                incident: id,
                base_revision: IN2_BASE_REVISION,
            },
        )
        .expect("the investigator server starts");

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("a client runtime");
        let names = runtime.block_on(async {
            let service = ()
                .serve(StreamableHttpClientTransport::from_uri(
                    server.endpoint().to_owned(),
                ))
                .await
                .expect("the client connects");
            let names = service
                .list_tools(None)
                .await
                .expect("list_tools answers")
                .tools
                .into_iter()
                .map(|tool| tool.name.to_string())
                .collect::<Vec<_>>();
            let _ = service.cancel().await;
            names
        });
        assert_eq!(names.len(), 6, "the six session tools, no more");
        assert_eq!(
            names.iter().map(String::as_str).collect::<Vec<_>>(),
            crate::runtime::INVESTIGATOR_TOOL_NAMES,
            "the investigator server serves exactly the six names"
        );

        // The chat surface is untouched: the static served list still holds
        // seven in compact order.
        let chat = KinewrightMcp::served_tools().expect("served tools");
        assert_eq!(chat.len(), 7);
        assert_eq!(
            chat.iter()
                .map(|tool| tool.name.as_ref())
                .collect::<Vec<_>>(),
            crate::runtime::COMPACT_TOOL_NAMES,
        );
        server.shutdown();
    }

    #[test]
    // One end-to-end session: build the branch, start the real server,
    // drive four round trips through the pump and read the shared log.
    // Every step is a precondition of the next, so there is nothing to
    // split out that would still be a test of the constructor.
    #[allow(clippy::too_many_lines)]
    fn in2_a_session_proposes_a_fix_through_the_real_constructor() {
        use std::sync::atomic::AtomicBool;

        use kinewright_core::{AgentDriver, SessionConfig};

        use kinewright_core::AgentEvent;

        use crate::{
            ConfirmationPolicy, ScriptedCall, ScriptedDriver, ScriptedTurn, SessionCounters,
            SessionFlow, SessionLimits, SessionObserver, SessionStop, SharedCounters, pump_session,
        };

        /// Keeps every tool result, so the assertions below read what the
        /// **server** answered rather than what the script asked for.
        #[derive(Default)]
        struct Results(Vec<(String, String)>);

        impl SessionObserver for Results {
            fn on_event(&mut self, event: &AgentEvent) -> SessionFlow {
                if let AgentEvent::ToolResult { name, result } = event {
                    self.0.push((name.clone(), result.clone()));
                }
                SessionFlow::Continue
            }

            fn on_tick(&mut self, _counters: &SessionCounters) -> SessionFlow {
                SessionFlow::Continue
            }
        }

        let (branch, playback, analysis, incidents, id) = in2_investigator_parts();
        // One edit on the branch, so `propose_fix` has a proposal to record.
        // The ordinary path for this is `prepare_edit_plan` + `commit_edit_plan`,
        // which a static script cannot drive because the plan id is only known
        // after the first call; the proposal's content is item 24's business
        // and what this test is about is the constructor's wiring.
        let (revision, _) = {
            let Event::QueryResult(QueryResult::Snapshot { revision, document }) =
                branch.request(Command::Query(Query::Snapshot)).unwrap()
            else {
                panic!("the branch answers a snapshot query");
            };
            (revision, document)
        };
        assert_eq!(revision, IN2_BASE_REVISION);
        assert!(matches!(
            branch
                .request(Command::DoBatchIfRevision {
                    expected: revision,
                    operations: vec![Operation::SplitClip {
                        clip: ClipId(1),
                        at: TimeCode(20),
                    }],
                })
                .unwrap(),
            Event::DocumentChanged { .. }
        ));

        let server = McpServer::start_investigator_session(
            branch,
            playback,
            analysis,
            Arc::new(NoopExporter),
            Arc::new(RwLock::new(None)),
            Arc::clone(&incidents),
            &INVESTIGATOR_CAPABILITY_DENYLIST,
            INVESTIGATOR_WORKER_THREADS,
            InvestigatorSessionContext {
                incident: id,
                base_revision: IN2_BASE_REVISION,
            },
        )
        .expect("the investigator server starts");

        // The broker the constructor built is stamped and is the short one.
        assert_eq!(server.confirmations().incident(), Some(id));
        assert_eq!(INVESTIGATOR_BROKER_TIMEOUT, Duration::from_secs(5));

        let call = |tool: &str, arguments: serde_json::Value| ScriptedCall {
            tool: tool.to_owned(),
            arguments,
        };
        let driver = ScriptedDriver::new(vec![ScriptedTurn::new(
            vec![
                call("get_timeline_state", json!({})),
                call(
                    "invoke_capability",
                    json!({"name": "get_incidents", "arguments": {}}),
                ),
                // Denied, over the wire, on the constructor's own server.
                call(
                    "invoke_capability",
                    json!({"name": "cancel_export", "arguments": {"job_id": 1}}),
                ),
                call(
                    "invoke_capability",
                    json!({
                        "name": "propose_fix",
                        "arguments": {
                            "incident_id": id.0,
                            "explanation": "split the clip where the take changes",
                        },
                    }),
                ),
            ],
            "proposed",
        )]);
        let mut session = driver
            .start_session(SessionConfig {
                mcp_url: Some(server.endpoint().to_owned()),
                tool_names: Some(
                    crate::runtime::INVESTIGATOR_TOOL_NAMES
                        .iter()
                        .map(|name| (*name).to_owned())
                        .collect(),
                ),
                ..SessionConfig::default()
            })
            .expect("the scripted session starts");
        let events = session.events();
        let mut prompts = std::iter::once("investigate".to_owned());
        let shared = Arc::new(SharedCounters::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut observer = Results::default();
        let (stop, spent) = pump_session(
            session.as_mut(),
            &events,
            &mut prompts,
            Some(&server.confirmations()),
            ConfirmationPolicy::RejectAndStop,
            &SessionLimits {
                max_turns: 4,
                max_wall_time: Duration::from_secs(30),
                max_tokens: None,
            },
            &shared,
            &cancel,
            &mut observer,
        );
        drop(session);

        assert_eq!(stop, SessionStop::Completed, "{spent:?}");
        assert_eq!(spent.tool_calls, 4, "four real round trips: {spent:?}");

        // Every assertion below reads the **server's** answer. Four results,
        // all through `invoke_capability` except the first.
        let results = observer.0;
        assert_eq!(results.len(), 4, "{results:?}");
        let bodies = results
            .iter()
            .map(|(_, result)| result.as_str())
            .collect::<Vec<_>>();
        assert!(
            bodies[0].contains("timeline_revision="),
            "the real dispatcher answered get_timeline_state: {}",
            bodies[0]
        );
        assert!(
            bodies[1].contains("incident"),
            "get_incidents reached the shared log: {}",
            bodies[1]
        );
        // **The denylist, over the wire, on the constructor's own server.**
        // This is what fails if `start_investigator_session` ever stops
        // passing `capability_denylist` through (reviewers' S4).
        assert!(
            bodies[2].contains("cancel_export") && bodies[2].contains("investigator session"),
            "cancel_export must be denied by the constructor's own denylist: {}",
            bodies[2]
        );
        assert!(
            !bodies[3].contains("rejected"),
            "propose_fix succeeded: {}",
            bodies[3]
        );

        // The proposal reached the project's own log, at the seeded revision.
        {
            let log = incidents.read().unwrap();
            let incident = log.get(id).unwrap();
            let proposal = incident
                .proposal
                .as_ref()
                .expect("propose_fix recorded through the real endpoint");
            assert_eq!(proposal.operation_count, 1);
            assert_eq!(proposal.base_revision, IN2_BASE_REVISION);
            assert!(!proposal.stale);
            assert_eq!(
                incident.state,
                IncidentState::Investigating,
                "the handler does not resolve the incident"
            );
        }
        // Nothing the session did raised a confirmation (IN2 §9 clause 3's
        // measured zero, on the population that can be non-zero).
        assert!(server.confirmations().pending_requests().is_empty());
        server.shutdown();
    }

    /// IN2 §4.6 rule 27's **premise**, asserted rather than assumed
    /// (reviewers' S8).
    ///
    /// Rule 27 says the session's only brokered path is `commit_edit_plan` →
    /// `apply_edit_plan`, and that it fires only for an operation the
    /// proposal's destructive check already refuses. Both pump-side broker
    /// tests raise the request by hand, which proves what the pump does with
    /// one and not that anything reachable can produce one. This drives the
    /// real path: a `RemoveBin` plan committed on the investigator service
    /// raises **exactly one** request, carrying the incident, and the commit
    /// is refused so the branch keeps its bin.
    #[test]
    fn in2_a_remove_bin_plan_raises_exactly_one_stamped_request() {
        let (service, incidents, id) = in2_investigator_service();
        let broker = service.confirmations.clone();
        assert_eq!(broker.incident(), Some(id));

        // A bin to remove, applied directly so the plan path is exercised only
        // by the destructive half.
        let (revision, _) = service.snapshot().unwrap();
        assert!(matches!(
            service
                .core
                .request(Command::DoBatchIfRevision {
                    expected: revision,
                    operations: vec![Operation::UpsertBin {
                        bin: kinewright_core::MediaBin {
                            id: kinewright_core::BinId(1),
                            name: "dailies".to_owned(),
                            parent: None,
                            assets: Vec::new(),
                        },
                    }],
                })
                .unwrap(),
            Event::DocumentChanged { .. }
        ));

        let (revision, _) = service.snapshot().unwrap();
        let prepared = service
            .call_blocking(
                CallToolRequestParams::new("prepare_edit_plan").with_arguments(
                    json!({
                        "expected_revision": revision,
                        "operations": [{"op": "remove_bin", "bin": 1}],
                    })
                    .as_object()
                    .unwrap()
                    .clone(),
                ),
            )
            .unwrap();
        assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
        let plan_id = prepared.structured_content.unwrap()["plan_id"]
            .as_u64()
            .expect("a prepared plan id");

        // `commit_edit_plan` blocks on the broker, so it runs on its own
        // thread while this one plays the pump's part.
        let committing = {
            let service = service.clone();
            std::thread::spawn(move || {
                service
                    .call_blocking(
                        CallToolRequestParams::new("commit_edit_plan").with_arguments(
                            json!({"plan_id": plan_id, "expected_revision": revision})
                                .as_object()
                                .unwrap()
                                .clone(),
                        ),
                    )
                    .unwrap()
            })
        };

        let mut requests = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(4);
        while requests.is_empty() && Instant::now() < deadline {
            requests = broker.pending_requests();
        }
        assert_eq!(
            requests.len(),
            1,
            "commit_edit_plan -> apply_edit_plan raises exactly one request"
        );
        assert_eq!(requests[0].tool_name, "apply_edit_plan");
        assert_eq!(
            requests[0].incident,
            Some(id),
            "IN2 §4.6 rule 25: the broker stamps every request it raises"
        );
        assert!(
            requests[0].description.contains("1 bin"),
            "the widened plan sentence: {}",
            requests[0].description
        );
        assert!(broker.reject(requests[0].id, crate::INVESTIGATOR_CONFIRMATION_REFUSAL));

        let committed = committing.join().unwrap();
        assert_eq!(committed.is_error, Some(true), "{committed:?}");
        let (_, document) = service.snapshot().unwrap();
        assert_eq!(
            document.catalog.bins.len(),
            1,
            "a refused confirmation leaves the branch untouched"
        );
        assert!(
            incidents
                .read()
                .unwrap()
                .get(id)
                .unwrap()
                .proposal
                .is_none()
        );
    }

    /// IN2 §4.1 rule 5 and §9.1 item 10's agent half: **both** proposal strings
    /// are capped on their serialised length, and nothing else in this crate
    /// pins them (reviewers' S3).
    ///
    /// Both caps are mutation-killing: dropping either
    /// `truncate_to_serialized_bytes` call in `propose_fix` fails this test
    /// and nothing else. JSON escaping is not length-preserving, so the raw
    /// input here is deliberately control characters and multi-byte text —
    /// capping the raw length would be a bet on which 240 bytes arrive.
    #[test]
    fn in2_both_proposal_strings_are_capped_on_their_serialised_length() {
        let (service, incidents, id) = in2_investigator_service();
        // Eight operations whose rendered lines comfortably exceed the cap.
        // Applied straight on the branch core: the proposal is the branch's
        // applied list however the edits got there, and the plan path is
        // item 24's business.
        for step in 1..=INVESTIGATOR_MAX_PROPOSAL_OPERATIONS {
            let (revision, _) = service.snapshot().unwrap();
            // CC1: an explicit override must declare itself a user override.
            let color_description = kinewright_core::ColorDescription {
                confidence_basis_points: u16::try_from(step).unwrap(),
                provenance: ColorProvenance::UserOverride,
                ..kinewright_core::ColorDescription::default()
            };
            let landed = service
                .core
                .request(Command::DoBatchIfRevision {
                    expected: revision,
                    operations: vec![Operation::SetAssetColorDescription {
                        asset: AssetId(1),
                        color_description,
                    }],
                })
                .unwrap();
            assert!(
                matches!(landed, Event::DocumentChanged { .. }),
                "branch edit {step} must land: {landed:?}"
            );
        }
        let raw_summary = proposal_summary(&service.applied_branch_operations().unwrap());
        assert!(
            kinewright_core::json_escaped_len(&raw_summary)
                > INVESTIGATOR_EXPLANATION_CEILING_BYTES,
            "the population must exceed the cap, or this test proves nothing: {} B",
            kinewright_core::json_escaped_len(&raw_summary)
        );

        // Control characters escape to six bytes each, and emoji to four.
        let explanation = format!(
            "{}{}{}",
            "\u{1}\n\"\\".repeat(200),
            "日本語のテイク".repeat(200),
            "🎬".repeat(200)
        );
        assert!(explanation.chars().count() > 2_000);
        let result = in2_propose(
            &service,
            &json!({"incident_id": id.0, "explanation": explanation}),
        );
        assert_eq!(result.is_error, Some(false), "{result:?}");

        let log = incidents.read().unwrap();
        let proposal = log.get(id).unwrap().proposal.as_ref().unwrap();
        for (field, text) in [
            ("explanation", &proposal.explanation),
            ("summary", &proposal.summary),
        ] {
            let serialised = serde_json::to_string(text).unwrap().len() - 2;
            assert!(
                serialised <= INVESTIGATOR_EXPLANATION_CEILING_BYTES,
                "{field} serialises to {serialised} B, over the 240 B cap"
            );
            assert_eq!(
                serialised,
                kinewright_core::json_escaped_len(text),
                "{field}: core's escaped-length accounting is what the cap uses"
            );
            // Truncation lands on a `char` boundary: the string is valid UTF-8
            // by construction, and re-serialising it is idempotent.
            assert_eq!(serde_json::to_string(text).unwrap().len() - 2, serialised);
        }
        assert!(
            proposal.summary.len() < raw_summary.len(),
            "the summary really was truncated"
        );
        assert_eq!(
            proposal.operation_count,
            INVESTIGATOR_MAX_PROPOSAL_OPERATIONS
        );
    }

    /// IN2 erratum D-R62 and the reviewers' N1/N2: the seventh refusal carries
    /// a code, in the same shape as the six.
    ///
    /// It is unreachable from an investigator server by construction — the
    /// context is what the constructor supplies — and fail-closed on every
    /// other one, which is what this asserts.
    #[test]
    fn in2_propose_fix_on_an_ordinary_server_refuses_with_a_code() {
        let (core, playback, analysis) = fixture();
        let service = KinewrightMcp::new(core, playback, analysis, ConfirmationBroker::default());
        let result = in2_propose(
            &service,
            &json!({"incident_id": 1, "explanation": "not an investigator"}),
        );
        assert_eq!(in2_refusal_code(&result), "investigator_context_missing");
        assert_eq!(
            result.structured_content.as_ref().unwrap()["field"],
            "incident_id"
        );
        assert!(
            result.content[0]
                .as_text()
                .unwrap()
                .text
                .starts_with("propose_fix rejected:"),
            "{result:?}"
        );
    }

    /// Perf follow-up: the direct served path is byte-for-byte the legacy
    /// full-registry-filtered path — the same 7 descriptors in the same
    /// served order, compared as serialized JSON so no field can drift
    /// silently while the shared `compact_*_tool` authority feeds both.
    #[test]
    fn served_tools_equal_serialized_filtered_registry() {
        let registry = KinewrightMcp::capability_tools().unwrap();
        let expected = registry
            .into_iter()
            .filter(|tool| crate::runtime::COMPACT_TOOL_NAMES.contains(&tool.name.as_ref()))
            .map(|tool| serde_json::to_value(&tool).unwrap())
            .collect::<Vec<_>>();
        let served = KinewrightMcp::served_tools().unwrap();
        let actual = served
            .iter()
            .map(|tool| serde_json::to_value(tool).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(actual, expected);
        let names = served
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>();
        assert_eq!(names, crate::runtime::COMPACT_TOOL_NAMES);
        assert_eq!(served.len(), 7);
    }

    /// Ignored release microbenchmark: the legacy full-registry-filtered
    /// path vs the direct cached served path, 100 iterations each.
    ///
    /// Run it in release and read the elapsed JSON from stdout:
    /// `cargo test -p kinewright-agent --release
    /// served_tools_direct_vs_legacy_filtered_microbench -- --ignored
    /// --nocapture`. It asserts nothing about speed — timing assertions
    /// flake — it reports.
    #[test]
    #[ignore = "manual release performance measurement"]
    fn served_tools_direct_vs_legacy_filtered_microbench() {
        use std::hint::black_box;

        const ITERATIONS: usize = 100;
        // Steady state: `start()` itself warms this cache on every real
        // server, so warm it here to keep the comparison deterministic.
        black_box(KinewrightMcp::served_tools().unwrap());

        let legacy_start = Instant::now();
        for _ in 0..ITERATIONS {
            let filtered = KinewrightMcp::capability_tools()
                .unwrap()
                .into_iter()
                .filter(|tool| crate::runtime::COMPACT_TOOL_NAMES.contains(&tool.name.as_ref()))
                .collect::<Vec<_>>();
            black_box(filtered);
        }
        let legacy_elapsed = legacy_start.elapsed();

        let direct_start = Instant::now();
        for _ in 0..ITERATIONS {
            black_box(KinewrightMcp::served_tools().unwrap());
        }
        let direct_elapsed = direct_start.elapsed();

        let report = serde_json::json!({
            "iterations": ITERATIONS,
            "legacy_filtered_elapsed_us": u64::try_from(legacy_elapsed.as_micros())
                .unwrap_or(u64::MAX),
            "direct_served_elapsed_us": u64::try_from(direct_elapsed.as_micros())
                .unwrap_or(u64::MAX),
        });
        println!("{report}");
    }

    /// Perf follow-up: every server runtime is bounded to 2 async workers
    /// by default while an explicit override still wins, pinned against
    /// the runtime's own worker metrics rather than only the resolver.
    #[test]
    fn runtime_worker_config_defaults_to_two_and_honors_override() {
        assert_eq!(DEFAULT_WORKER_THREADS, 2);
        assert_eq!(resolve_worker_threads(None), DEFAULT_WORKER_THREADS);
        assert_eq!(
            resolve_worker_threads(Some(INVESTIGATOR_WORKER_THREADS)),
            INVESTIGATOR_WORKER_THREADS
        );
        assert_eq!(resolve_worker_threads(Some(4)), 4);

        let default_runtime = build_server_runtime(None);
        assert_eq!(default_runtime.metrics().num_workers(), 2);
        let override_runtime = build_server_runtime(Some(1));
        assert_eq!(override_runtime.metrics().num_workers(), 1);
    }
    include!("orchestration/server_tests.rs");
}

fn task_control_tools() -> Vec<Tool> {
    crate::writer_host::task_mcp::CAPABILITIES
        .iter()
        .map(|(name, description)| {
            let schema = crate::writer_host::task_mcp::schema::capability(name);
            Tool::new(
                *name,
                *description,
                std::sync::Arc::new(schema.as_object().expect("schema object").clone()),
            )
        })
        .collect()
}

/// Fixed v1 schemas shared across every task with the same durable role.
pub(crate) fn task_role_tools(
    role: crate::orchestration::orchestration_records::Role,
) -> Result<Vec<Tool>, SchemaError> {
    use crate::orchestration::orchestration_records::Role;
    static DIRECTOR: OnceLock<Result<Vec<Tool>, String>> = OnceLock::new();
    static EDITOR: OnceLock<Result<Vec<Tool>, String>> = OnceLock::new();
    static REVIEWER: OnceLock<Result<Vec<Tool>, String>> = OnceLock::new();
    static SPECIALIST: OnceLock<Result<Vec<Tool>, String>> = OnceLock::new();
    let cache = match role {
        Role::Director => &DIRECTOR,
        Role::Reviewer => &REVIEWER,
        Role::Editor => &EDITOR,
        Role::Motion | Role::Audio | Role::Colour => &SPECIALIST,
    };
    cache
        .get_or_init(|| {
            task_role_tools_uncached(crate::writer_host::task_mcp::manifest::names(role))
        })
        .clone()
        .map_err(SchemaError::UnknownTool)
}

fn task_role_tools_uncached(names: &[&'static str]) -> Result<Vec<Tool>, String> {
    let mut controls = task_control_tools();
    controls.extend(dialogue_dispatch::tools());
    names
        .iter()
        .map(|name| {
            match *name {
                "get_timeline_state" => Some(compact_get_timeline_state_tool()),
                "get_timeline_transcript" => Some(dialogue_dispatch::transcript_tool()),
                "prepare_edit_plan" => Some(task_prepare_edit_plan_tool()),
                "commit_edit_plan" => Some(compact_commit_edit_plan_tool()),
                "discard_edit_plan" => Some(compact_discard_edit_plan_tool()),
                "read_task_result"
                | "read_task_evidence"
                | "read_child_result"
                | "read_review_stills" => {
                    let schema = crate::writer_host::task_mcp::schema::context_read(name);
                    Some(Tool::new(
                        *name,
                        match *name {
                            "read_task_result" => "Read a host-owned result reference once (20 KiB limit). For larger results use read_child_result with the published child and source head. The eight-page task budget is shared by all three read tools. Reading never widens edit authority.",
                            "read_task_evidence" => "Read revision-bound timeline, original text, proof or owned media samples in pages up to 24 KiB. Child proof revisions must name the child's durable result head. Eight distinct pages shared across all three read tools. Exact page retries cost no extra expansion. Media retries re-decode. Verification still running invites retry shortly at no page cost; on a decode or seek timeout, don't retry this read; replan without guessing. Reading never widens edit authority.",
                            "read_review_stills" => "Reviewer-only read of paged decoded PNG stills and frozen overlay reference stills for the active output review artifact. Returns capped PNG image blocks and bound still IDs covering opening, middle, end, cuts, overlay transitions, and repaired or commented regions. Every planned still must be reviewed and cited in the visual judgment. Reading never widens edit authority.",
                            _ => "Read a direct child's published records, including explanation, delta, artifacts, evidence, projected usage and history, in pages up to 24 KiB. Supply its exact result reference and source head. Eight distinct pages shared across all three read tools; exact page retries cost no extra expansion. Artifact and evidence rows precede bulk records. Oversized records are explicitly omitted; an omitted artifact or evidence record prevents acceptance. Judge note and proof fate from the records. Reading never widens edit authority.",
                        },
                        Arc::new(schema.as_object().unwrap().clone()),
                    ))
                }
                _ => controls.iter().find(|tool| tool.name == *name).cloned(),
            }
            .ok_or_else(|| (*name).to_owned())
        })
        .collect()
}

fn task_prepare_edit_plan_tool() -> Tool {
    let mut tool = compact_prepare_edit_plan_tool();
    let mut schema = serde_json::to_value(&tool.input_schema).unwrap();
    let operations = operation_tools().expect("compiled operation schemas");
    let mut variants = Vec::new();
    for definition in operations {
        let input = serde_json::to_value(&definition.tool.input_schema).unwrap();
        if schema.get("$defs").is_none() {
            schema["$defs"] = input["$defs"].clone();
        }
        let mut variant = input["allOf"][0].clone();
        variant["properties"]["op"] = serde_json::json!({"const":definition.tool.name});
        if let Some(required) = variant["required"].as_array_mut() {
            required.push(serde_json::json!("op"));
        } else {
            variant["required"] = serde_json::json!(["op"]);
        }
        variants.push(variant);
    }
    schema["properties"]["operations"]["items"] = serde_json::json!({"oneOf":variants});
    tool.input_schema = Arc::new(schema.as_object().unwrap().clone());
    tool
}

#[cfg(test)]
mod te1_surface_tests {
    #[test]
    fn te12_missing_role_descriptor_is_refused_without_a_partial_manifest() {
        let result = std::panic::catch_unwind(|| {
            super::task_role_tools_uncached(&["task_status", "missing_task_tool"])
        })
        .unwrap_or_else(|_| panic!("TE12_SCHEMA_DRIFT_REFUSED: assembly panicked"));
        assert!(
            matches!(result, Err(name) if name == "missing_task_tool"),
            "TE12_SCHEMA_DRIFT_REFUSED"
        );
    }
    #[test]
    fn te12_current_role_manifests_match_declared_tools_and_schemas() {
        let hashes = [
            crate::orchestration::orchestration_records::Role::Director,
            crate::orchestration::orchestration_records::Role::Editor,
            crate::orchestration::orchestration_records::Role::Motion,
            crate::orchestration::orchestration_records::Role::Audio,
            crate::orchestration::orchestration_records::Role::Colour,
            crate::orchestration::orchestration_records::Role::Reviewer,
        ]
        .map(|role| {
            let tools = super::task_role_tools(role).unwrap();
            assert_eq!(
                tools.iter().map(|t| t.name.as_ref()).collect::<Vec<_>>(),
                crate::writer_host::task_mcp::manifest::names(role)
            );
            kinewright_media::sha256_bytes(&serde_json::to_vec(&tools).unwrap())
        });
        println!("TE12_MANIFESTS {hashes:?}");
        let expected: Vec<String> =
            serde_json::from_str(include_str!("../tests/fixtures/te14-manifests.json")).unwrap();
        if let Some(path) = std::env::var_os("KINEWRIGHT_TE14_CAPTURE") {
            std::fs::write(
                std::path::Path::new(&path).join("te14-manifests.json"),
                serde_json::to_vec(&hashes).unwrap(),
            )
            .unwrap();
        } else {
            assert_eq!(
                hashes.as_slice(),
                expected.as_slice(),
                "TE12_ROLE_SCHEMA_GOLDENS"
            );
        }
        let instructions = kinewright_media::sha256_bytes(
            crate::writer_host::codex_instructions::CODEX_INSTRUCTIONS.as_bytes(),
        );
        println!("TE12_INSTRUCTIONS {instructions}");
        let expected: String =
            serde_json::from_str(include_str!("../tests/fixtures/te14-instructions.json")).unwrap();
        if let Some(path) = std::env::var_os("KINEWRIGHT_TE14_CAPTURE") {
            std::fs::write(
                std::path::Path::new(&path).join("te14-instructions.json"),
                serde_json::to_vec(&instructions).unwrap(),
            )
            .unwrap();
        } else {
            assert_eq!(instructions, expected, "TE12_CROSS_PLATFORM_INSTRUCTIONS");
        }
    }
}
