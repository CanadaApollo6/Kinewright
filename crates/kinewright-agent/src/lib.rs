//! `MCP` tools and installed-agent CLI drivers for the live `Kinewright` process.

#[cfg(test)]
#[global_allocator]
static TEST_HEAP: &stats_alloc::StatsAlloc<std::alloc::System> = &stats_alloc::INSTRUMENTED_SYSTEM;

// S4 C2
#[path = "orchestration/execution_claim.rs"]
pub mod execution_claim;
#[path = "orchestration/guardian.rs"]
pub mod guardian;
pub mod job_guardian;
// S4b C2
#[cfg(target_os = "linux")]
#[path = "orchestration/codex_credentials.rs"]
mod codex_credentials;
#[cfg(target_os = "linux")]
#[path = "orchestration/codex_qualification.rs"]
mod codex_qualification;
// Native Claude and Codex share the hardened host-owned launch boundary.
#[cfg(target_os = "linux")]
#[path = "orchestration/claude_credentials.rs"]
mod claude_credentials;
#[cfg(target_os = "linux")]
#[path = "orchestration/claude_qualification.rs"]
mod claude_qualification;
#[cfg(target_os = "linux")]
#[path = "orchestration/native_launcher.rs"]
pub(crate) mod native_launcher;
#[cfg(target_os = "linux")]
#[path = "orchestration/native_runtime.rs"]
mod native_runtime;
#[cfg(target_os = "linux")]
#[path = "orchestration/provider_pipes.rs"]
pub mod provider_pipes;
#[cfg(target_os = "linux")]
#[path = "orchestration/version_probe.rs"]
mod version_probe;

mod acp;
mod acp_drivers;
mod acp_session;
mod audio_qc_tool;
mod audio_repair_tool;
mod branch;
mod child_process;
mod color_qc_tool;
mod color_scopes;
mod color_status;
mod copilot;
mod cursor;
#[cfg(feature = "eval-harness")]
pub mod cut_score;
mod detection_probe;
pub mod dialogue_measurements;
pub mod dialogue_tools;
mod drivers;
mod durable_branch;
/// The eval harness. Gated with the fixture data it consumes: `eval.rs`
/// imports `kinewright_core::au6_scenarios` at module scope, which only
/// exists under core's `test-util`, so a build of this crate with
/// `default-features = false` (the app's) cannot compile the module and has
/// no caller for it. `kinewright-eval` keeps the default feature and sees it.
#[cfg(feature = "eval-harness")]
pub mod eval;
pub mod export_queue;
pub mod fixture_pack;
mod harness;
/// Job A predecessor-compatible, observational evaluation harness.
#[cfg(feature = "eval-harness")]
pub mod ja_harness;
mod local_editing;
mod models;
#[cfg(feature = "te1-eval")]
pub mod te1_eval;
pub use local_editing::LocalEditingSession;
mod motion;
mod muse;
/// Studio command kernel. Persistence remains disabled until the S3 H1 handoff.
pub mod orchestration;
mod project_format;
mod protocol;
mod usage_observer;
#[cfg(feature = "eval-harness")]
#[doc(hidden)]
pub use detection_probe::witness as detection_probe_witness;
mod provider_stderr;
#[cfg(feature = "eval-harness")]
#[doc(hidden)]
pub use provider_stderr::witness as adapter_stderr_witness;
pub mod graphic_copy;
mod render;
mod runtime;
mod schema;
/// The production scripted driver (IN2 §8). Not feature-gated: the
/// application's own tests reach it under `default-features = false`.
mod scripted;
mod server;
pub use server::{matte_tracking, tracked_graphics};
/// The session pump (IN2 §3.5). Not feature-gated, for the same reason.
mod session;
mod shots;
mod silence;
mod solo;
pub mod sound_cue;
/// Authenticated project writer and UI-free session owner.
pub mod writer_host;

pub use acp_drivers::{
    DEVIN_SANDBOX_NOTICE, DevinDriver, KIMI_SANDBOX_NOTICE, KIRO_SANDBOX_NOTICE, KimiDriver,
    KiroDriver, OPENCODE_SANDBOX_NOTICE, OpenCodeDriver, QWEN_SANDBOX_NOTICE, QwenDriver,
    devin_models, kimi_models, kiro_models, opencode_models, qwen_models,
};
pub use branch::{
    BranchApplyOutcome, BranchComparison, BranchError, ProposalOrigin, TimelineBranch,
    apply_rebased_to_live, apply_to_live,
};
pub use color_scopes::plan_measured_shot_match;
pub use copilot::{COPILOT_SANDBOX_NOTICE, CopilotDriver, copilot_models};
pub use cursor::{CURSOR_SANDBOX_NOTICE, CursorAcpDriver, cursor_models};
pub use drivers::{CODEX_SANDBOX_NOTICE, ClaudeCodeDriver, CodexDriver};
pub use durable_branch::DurableTimelineBranch;
pub use harness::{HARNESS_KEYS, harness_driver};
pub use models::{
    CLAUDE_ULTRACODE, ModelChoice, ServiceTier, claude_models, codex_default_model, codex_models,
    common_efforts, common_tiers,
};
pub use motion::{
    MOTION_PRESETS, MotionOptions, MotionPlan, MotionPlanArgs, MotionPlanError, MotionPreset,
    TITLE_MOTION_PRESETS, plan_motion, plan_motion_in_range, plan_motion_with_options,
};
pub use muse::{MUSE_SANDBOX_NOTICE, MuseDriver, muse_models};
pub use render::{render_asset_transcript, render_clip_info, render_timeline_state};
pub use runtime::{
    CapabilityDescriptor, CapabilityKind, EditPlanPreview, INVESTIGATOR_TOOL_NAMES, PreparedPlanId,
    ResultSize, ResultSizeMetrics, ToolSurfaceMetrics, compact_tool_names,
    is_destructive_operation,
};
pub use schema::{capability_tool_names, operation_tool_name, operation_tools};
pub use scripted::{
    SCRIPTED_HARNESS_ID, ScriptedCall, ScriptedCost, ScriptedDriver, ScriptedSession, ScriptedTurn,
};
pub use server::{
    BlenderSetup, ConfirmationBroker, ConfirmationRequest, IN1_INCIDENT_SERIALIZED_BYTES,
    IN1_INCIDENT_SERIALIZED_CEILING_BYTES, INVESTIGATOR_BROKER_TIMEOUT,
    INVESTIGATOR_CAPABILITY_DENYLIST, INVESTIGATOR_WORKER_THREADS, IncidentLogHandle,
    InvestigatorSessionContext, MIX_MEASUREMENT_SAMPLE_RATE, McpServer, McpServerError,
    ProjectDecisionReader, capability_tool_metrics, mirror_agent_cost,
};
pub use session::{
    BudgetKind, CANCELLED_BY_OWNER, ConfirmationPolicy, INVESTIGATOR_CONFIRMATION_REFUSAL,
    LiveResponseOutcome, PromptPoll, QuietObserver, SessionCost, SessionCounters, SessionFlow,
    SessionLimits, SessionObserver, SessionStop, SharedCounters, StopReason, StudioPromptQueue,
    StudioPromptSender, StudioResponseQueue, StudioResponseSender, pump_session,
    studio_prompt_queue, studio_response_queue,
};
pub use silence::{
    shrink_silence_span_for_cutting, shrink_silence_span_for_cutting_with_transcript,
    silence_cut_margin_frames,
};
pub use solo::{
    SOLO_FRAMING_BYTES, SOLO_PNG_BUDGET_BYTES, SOLO_REPORT_BUDGET_BYTES, SOLO_WIRE_BUDGET_BYTES,
    SoloArgs, SoloContext, SoloError, SoloStrip, preview_solo, sample_offsets,
};

#[cfg(target_os = "linux")]
#[path = "orchestration/effect_pump.rs"]
pub(crate) mod effect_pump;

#[cfg(all(target_os = "linux", feature = "eval-harness"))]
#[doc(hidden)]
pub mod network_probe;

#[cfg(target_os = "linux")]
#[path = "orchestration/executable_images.rs"]
pub(crate) mod executable_images;
