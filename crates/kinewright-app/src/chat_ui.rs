use kinewright_project::operation_actor::Core;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use eframe::egui;
use kinewright_agent::{
    BranchApplyOutcome, BranchComparison, BranchError, CODEX_SANDBOX_NOTICE, CURSOR_SANDBOX_NOTICE,
    ConfirmationBroker, ConfirmationRequest, McpServer, TimelineBranch, compact_tool_names,
    harness_driver,
};
use kinewright_core::{
    AgentError, AgentEvent, AgentSession, Analysis, AuthenticationStatus, Command, Document, Event,
    Export, HarnessInfo, IncidentObservation, IncidentSubject, LabelIncident, Playback, QaSeverity,
    SessionConfig, TimeCode, TimelineRevision, qa_document,
};
use serde::Serialize;

use crate::{
    app::KinewrightApp,
    icons::Icon,
    project::{IncidentLogHandle, ProjectPathHandle, ProjectSession, index_after_close},
    theme::{self, color, radius, size, space, type_size},
};

mod decisions;

pub(crate) fn composer_edit(input: &mut String) -> egui::TextEdit<'_> {
    // Single-line edits silently turn pasted line breaks into spaces.
    egui::TextEdit::multiline(input)
        .return_key(egui::KeyboardShortcut::new(
            egui::Modifiers::SHIFT,
            egui::Key::Enter,
        ))
        .desired_width(f32::INFINITY)
}

pub(crate) fn composer_entered(response: &egui::Response) -> bool {
    response.has_focus()
        && response.ctx.input(|input| {
            input.events.iter().any(|event| {
                matches!(
                    event,
                    egui::Event::Key { key: egui::Key::Enter, pressed: true, modifiers, .. }
                        if !modifiers.shift
                )
            })
        })
}

const AGENT_HARNESS_MEMORY_ID: &str = "kinewright-agent-harness";

/// How many harnesses the app knows about, taken from the agent crate's
/// registry so the picker, [`AgentHarnessChoice::ALL`] and the per-harness
/// state array on [`KinewrightApp`] cannot drift apart.
pub(crate) const HARNESS_COUNT: usize = kinewright_agent::HARNESS_KEYS.len();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentHarnessChoice {
    ClaudeCode,
    Codex,
    Cursor,
    Muse,
    OpenCode,
    Qwen,
    Kimi,
    Kiro,
    Devin,
    Copilot,
}

impl AgentHarnessChoice {
    /// Every harness in picker order; the index doubles as the position in
    /// [`HarnessUiState`] storage on [`KinewrightApp`].
    pub(crate) const ALL: [Self; HARNESS_COUNT] = [
        Self::ClaudeCode,
        Self::Codex,
        Self::Cursor,
        Self::Muse,
        Self::OpenCode,
        Self::Qwen,
        Self::Kimi,
        Self::Kiro,
        Self::Devin,
        Self::Copilot,
    ];

    pub(crate) const fn index(self) -> usize {
        match self {
            Self::ClaudeCode => 0,
            Self::Codex => 1,
            Self::Cursor => 2,
            Self::Muse => 3,
            Self::OpenCode => 4,
            Self::Qwen => 5,
            Self::Kimi => 6,
            Self::Kiro => 7,
            Self::Devin => 8,
            Self::Copilot => 9,
        }
    }

    pub(crate) fn key(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Cursor => "cursor",
            Self::Muse => "muse",
            Self::OpenCode => "opencode",
            Self::Qwen => "qwen",
            Self::Kimi => "kimi",
            Self::Kiro => "kiro",
            Self::Devin => "devin",
            Self::Copilot => "copilot",
        }
    }

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::ClaudeCode => "Claude Code",
            Self::Codex => "Codex",
            Self::Cursor => "Cursor",
            Self::Muse => "Muse",
            Self::OpenCode => "OpenCode",
            Self::Qwen => "Qwen",
            Self::Kimi => "Kimi",
            Self::Kiro => "Kiro",
            Self::Devin => "Devin",
            Self::Copilot => "Copilot",
        }
    }

    pub(crate) fn from_key(key: &str) -> Option<Self> {
        match key {
            "claude-code" => Some(Self::ClaudeCode),
            "codex" => Some(Self::Codex),
            "cursor" => Some(Self::Cursor),
            "muse" => Some(Self::Muse),
            "opencode" => Some(Self::OpenCode),
            "qwen" => Some(Self::Qwen),
            "kimi" => Some(Self::Kimi),
            "kiro" => Some(Self::Kiro),
            "devin" => Some(Self::Devin),
            "copilot" => Some(Self::Copilot),
            _ => None,
        }
    }

    /// The harness's brand mark (already in its brand color - not tinted).
    pub(crate) fn brand_icon(self) -> Icon {
        match self {
            Self::ClaudeCode => Icon::BrandClaude,
            Self::Codex => Icon::BrandOpenAi,
            Self::Cursor => Icon::BrandCursor,
            Self::Muse => Icon::BrandMuse,
            Self::OpenCode => Icon::BrandOpenCode,
            Self::Qwen => Icon::BrandQwen,
            Self::Kimi => Icon::BrandKimi,
            Self::Kiro => Icon::BrandKiro,
            Self::Devin => Icon::BrandDevin,
            Self::Copilot => Icon::BrandCopilot,
        }
    }

    pub(crate) const fn install_url(self) -> &'static str {
        match self {
            Self::ClaudeCode => "https://code.claude.com/docs/en/setup",
            Self::Codex => "https://developers.openai.com/codex/quickstart",
            Self::Cursor => "https://cursor.com/docs/cli",
            Self::Muse => "https://dev.meta.ai",
            Self::OpenCode => "https://opencode.ai",
            Self::Qwen => "https://github.com/QwenLM/qwen-code",
            Self::Kimi => "https://github.com/MoonshotAI/kimi-cli",
            Self::Kiro => "https://kiro.dev/docs/cli",
            Self::Devin => "https://docs.devin.ai",
            Self::Copilot => "https://docs.github.com/copilot/how-tos/copilot-cli",
        }
    }

    /// The sandbox boundary the picker hover states, if the harness needs
    /// one beyond the scratch directory every session already gets.
    pub(crate) fn sandbox_notice(self) -> Option<&'static str> {
        match self {
            Self::ClaudeCode => None,
            Self::Codex => Some(CODEX_SANDBOX_NOTICE),
            Self::Cursor => Some(CURSOR_SANDBOX_NOTICE),
            Self::Muse => Some(kinewright_agent::MUSE_SANDBOX_NOTICE),
            Self::OpenCode => Some(kinewright_agent::OPENCODE_SANDBOX_NOTICE),
            Self::Qwen => Some(kinewright_agent::QWEN_SANDBOX_NOTICE),
            Self::Kimi => Some(kinewright_agent::KIMI_SANDBOX_NOTICE),
            Self::Kiro => Some(kinewright_agent::KIRO_SANDBOX_NOTICE),
            Self::Devin => Some(kinewright_agent::DEVIN_SANDBOX_NOTICE),
            Self::Copilot => Some(kinewright_agent::COPILOT_SANDBOX_NOTICE),
        }
    }

    const fn model_memory_id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "kinewright-agent-model-claude-code",
            Self::Codex => "kinewright-agent-model-codex",
            Self::Cursor => "kinewright-agent-model-cursor",
            Self::Muse => "kinewright-agent-model-muse",
            Self::OpenCode => "kinewright-agent-model-opencode",
            Self::Qwen => "kinewright-agent-model-qwen",
            Self::Kimi => "kinewright-agent-model-kimi",
            Self::Kiro => "kinewright-agent-model-kiro",
            Self::Devin => "kinewright-agent-model-devin",
            Self::Copilot => "kinewright-agent-model-copilot",
        }
    }

    const fn effort_memory_id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "kinewright-agent-effort-claude-code",
            Self::Codex => "kinewright-agent-effort-codex",
            Self::Cursor => "kinewright-agent-effort-cursor",
            Self::Muse => "kinewright-agent-effort-muse",
            Self::OpenCode => "kinewright-agent-effort-opencode",
            Self::Qwen => "kinewright-agent-effort-qwen",
            Self::Kimi => "kinewright-agent-effort-kimi",
            Self::Kiro => "kinewright-agent-effort-kiro",
            Self::Devin => "kinewright-agent-effort-devin",
            Self::Copilot => "kinewright-agent-effort-copilot",
        }
    }

    const fn tier_memory_id(self) -> &'static str {
        match self {
            Self::ClaudeCode => "kinewright-agent-tier-claude-code",
            Self::Codex => "kinewright-agent-tier-codex",
            Self::Cursor => "kinewright-agent-tier-cursor",
            Self::Muse => "kinewright-agent-tier-muse",
            Self::OpenCode => "kinewright-agent-tier-opencode",
            Self::Qwen => "kinewright-agent-tier-qwen",
            Self::Kimi => "kinewright-agent-tier-kimi",
            Self::Kiro => "kinewright-agent-tier-kiro",
            Self::Devin => "kinewright-agent-tier-devin",
            Self::Copilot => "kinewright-agent-tier-copilot",
        }
    }
}

/// Per-harness UI state: detection, the model catalog, and the user's
/// remembered model/effort/tier picks. Stored as one array on the app indexed
/// by [`AgentHarnessChoice::index`].
#[derive(Debug, Clone, Default)]
pub(crate) struct HarnessUiState {
    pub info: Option<HarnessInfo>,
    /// Whether the probe thread has reported on this harness yet. Until it
    /// has, `info: None` means "not looked yet", not "not installed", and
    /// the settings card says so.
    pub detected: bool,
    /// Selectable models; `None` chosen means the CLI's default.
    pub models: Vec<kinewright_agent::ModelChoice>,
    /// Whether the background catalog loader has reported for this harness.
    /// Remembered picks are only validated once the catalog has landed, so a
    /// slow CLI never wipes them.
    pub models_loaded: bool,
    pub model: Option<String>,
    pub effort: Option<String>,
    /// Service tier id; `None` means the provider's standard tier (only
    /// offered where the harness catalog advertises tiers).
    pub tier: Option<String>,
    /// The model the Codex CLI's config actually runs as its default, so the
    /// picker's "Default" resolves to that model's real efforts and tiers.
    pub default_model: Option<String>,
}

/// One delivery from the background harness-probe thread.
///
/// Detection and the model catalogs both spawn the harness CLI — ten
/// `detect()` calls cost seconds on this machine and several of them are
/// network round trips — so neither runs on the frame and both arrive here.
pub(crate) enum HarnessUpdate {
    /// One harness's CLI, or `None` when it is not installed. Always sent,
    /// so the card can stop saying "detecting" either way.
    Detected(AgentHarnessChoice, Box<Option<HarnessInfo>>),
    /// One harness's model catalog, and (Codex only) the CLI config's
    /// default model.
    Catalog(
        AgentHarnessChoice,
        Vec<kinewright_agent::ModelChoice>,
        Option<String>,
    ),
}

/// Detect one harness's CLI. Runs on the probe thread, never on the frame:
/// `detect()` spawns up to three children, and `--version`/auth probes carry
/// their own timeout rather than hanging the caller.
pub(crate) fn detect_harness(harness: AgentHarnessChoice) -> Option<HarnessInfo> {
    harness_driver(harness.key())?.detect()
}

/// Fold one probe delivery into the per-harness state. Split out from the
/// pump so the "detecting" contract is testable without an app: until the
/// `Detected` arrives, `info: None` means "not looked yet" and the settings
/// card must not claim the CLI is missing.
pub(crate) fn apply_harness_update(
    harness: &mut [HarnessUiState; HARNESS_COUNT],
    update: HarnessUpdate,
) {
    match update {
        HarnessUpdate::Detected(choice, info) => {
            let state = &mut harness[choice.index()];
            state.info = *info;
            state.detected = true;
        }
        HarnessUpdate::Catalog(choice, models, default_model) => {
            let state = &mut harness[choice.index()];
            state.models = models;
            state.models_loaded = true;
            if default_model.is_some() {
                state.default_model = default_model;
            }
        }
    }
}

/// Probe every harness: detection first, so the picker fills in as soon as
/// it can, then the catalogs.
pub(crate) fn probe_harnesses(updates: &crossbeam_channel::Sender<HarnessUpdate>) {
    for choice in AgentHarnessChoice::ALL {
        let detected = HarnessUpdate::Detected(choice, Box::new(detect_harness(choice)));
        if updates.send(detected).is_err() {
            return;
        }
    }
    for choice in AgentHarnessChoice::ALL {
        let models = load_harness_models(choice);
        let default_model = (choice == AgentHarnessChoice::Codex)
            .then(kinewright_agent::codex_default_model)
            .flatten();
        if updates
            .send(HarnessUpdate::Catalog(choice, models, default_model))
            .is_err()
        {
            return;
        }
    }
}

/// Load one harness's model catalog. Some catalogs spawn their CLI, so this
/// runs on the background loader thread, never on the frame.
pub(crate) fn load_harness_models(
    harness: AgentHarnessChoice,
) -> Vec<kinewright_agent::ModelChoice> {
    match harness {
        AgentHarnessChoice::ClaudeCode => kinewright_agent::claude_models(),
        AgentHarnessChoice::Codex => kinewright_agent::codex_models(),
        AgentHarnessChoice::Cursor => kinewright_agent::cursor_models(),
        AgentHarnessChoice::Muse => kinewright_agent::muse_models(),
        AgentHarnessChoice::OpenCode => kinewright_agent::opencode_models(),
        AgentHarnessChoice::Qwen => kinewright_agent::qwen_models(),
        AgentHarnessChoice::Kimi => kinewright_agent::kimi_models(),
        AgentHarnessChoice::Kiro => kinewright_agent::kiro_models(),
        AgentHarnessChoice::Devin => kinewright_agent::devin_models(),
        AgentHarnessChoice::Copilot => kinewright_agent::copilot_models(),
    }
}

#[derive(Clone)]
pub(crate) enum ChatEntry {
    User(String),
    Text(String),
    /// What a `/decisions` command showed, or why it was refused.
    Decisions(Result<String, String>),
    ToolCall {
        name: String,
        arguments: String,
    },
    ToolResult {
        name: String,
        result: String,
    },
    Cost {
        input_tokens: u64,
        cached_input_tokens: Option<u64>,
        output_tokens: u64,
        reasoning_output_tokens: Option<u64>,
    },
    /// A watchable diff: one applied agent edit with its changed span.
    EditCard {
        summary: String,
        start: TimeCode,
        end: TimeCode,
        /// Pre-rolled review position (a couple of seconds before `start`).
        cue: TimeCode,
    },
}

/// A deferred action from an edit card in the session stream.
pub(crate) enum EditCardAction {
    Review(TimeCode),
    Undo,
}

/// Re-review B D2: what a branch-frame review was asked for.
pub(crate) struct BranchReview {
    generation: u64,
    /// Unique in the process: found in the focused project only if that
    /// is still the requester.
    thread_id: u64,
    stamp: kinewright_core::FrameStamp,
    document: Arc<Document>,
}

enum BranchReviewAction {
    Compare,
    Review(Arc<Document>),
    Merge,
    CherryPick,
    Discard,
}

/// Session token usage. Dollar figures are deliberately not surfaced: the
/// supported harnesses run on flat-fee subscriptions, so a running cost
/// readout is noise; the per-thread Stop control remains available instead.
#[derive(Debug, Clone, Default)]
pub(crate) struct UsageAccumulator {
    pub(crate) input: u64,
    pub(crate) cached_input: u64,
    pub(crate) output: u64,
    pub(crate) reasoning_output: u64,
}

impl UsageAccumulator {
    pub(crate) fn record(&mut self, event: &AgentEvent) {
        if let AgentEvent::Cost {
            input_tokens,
            cached_input_tokens,
            output_tokens,
            reasoning_output_tokens,
            ..
        } = event
        {
            self.input = self.input.saturating_add(*input_tokens);
            self.cached_input = self
                .cached_input
                .saturating_add(cached_input_tokens.unwrap_or(0));
            self.output = self.output.saturating_add(*output_tokens);
            self.reasoning_output = self
                .reasoning_output
                .saturating_add(reasoning_output_tokens.unwrap_or(0));
        }
    }

    pub(crate) fn reset_usage(&mut self) {
        self.input = 0;
        self.cached_input = 0;
        self.output = 0;
        self.reasoning_output = 0;
    }
}

/// Site 6's note (`IN2B` §7 rule 1): the branch comparison's error over
/// the chat panel's own subject, edged by the last noted message —
/// `compare()` runs per frame (BP5), so novelty is the caller's memory
/// and this fn only shapes. `Ok` clears. Pure: no clock, no document,
/// no log.
pub(crate) fn chat_panel_observation(
    last_noted: Option<&String>,
    compare: &Result<BranchComparison, BranchError>,
    revision: TimelineRevision,
) -> (Option<IncidentObservation>, Option<String>) {
    let Err(error) = compare else {
        return (None, None);
    };
    let message = error.to_string();
    if last_noted.map(String::as_str) == Some(message.as_str()) {
        return (None, last_noted.cloned());
    }
    let mut observation = error.incident_observation(IncidentSubject::Agent, revision);
    observation.observed = format!("Branch: {}", observation.observed);
    observation.transient = true;
    (Some(observation), Some(message))
}

/// Re-review B D2: thread identities, unique in the process and never
/// reused, so a reply finds its thread whatever was removed before it.
static NEXT_THREAD_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

pub(crate) struct AgentThread {
    /// Stable identity (an index shifts when an earlier thread closes).
    pub(crate) id: u64,
    pub(crate) name: String,
    pub(crate) harness: AgentHarnessChoice,
    pub(crate) session: Option<Box<dyn AgentSession>>,
    received_decisions: bool,
    pub(crate) host_chat: Option<crate::ja1_chat::HostChat>,
    pub(crate) events: Option<crossbeam_channel::Receiver<AgentEvent>>,
    pub(crate) running: bool,
    pub(crate) input: String,
    pub(crate) usage: UsageAccumulator,
    pub(crate) chat: Vec<ChatEntry>,
    pub(crate) branch: TimelineBranch,
    /// The last noted `compare()` failure (§7 rule 3): `None` at thread
    /// creation and after any success, `Some(m)` after noting `m`.
    pub(crate) branch_compare_noted: Option<String>,
    pub(crate) mcp_server: Option<McpServer>,
    pub(crate) confirmations: Option<ConfirmationBroker>,
    pub(crate) pending_confirmations: Vec<ConfirmationRequest>,
    pub(crate) selected_operations: BTreeSet<usize>,
    pub(crate) provenance: BranchProvenance,
    last_activity: Instant,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum ProvenanceKind {
    Prompt,
    Inspection,
    Proof,
    ToolResult,
    Approval,
    OperationSnapshot,
    Qa,
    Decision,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ProvenanceEvent {
    sequence: u64,
    kind: ProvenanceKind,
    detail: String,
}

#[derive(Debug, Clone, Default, Serialize)]
pub(crate) struct BranchProvenance {
    events: Vec<ProvenanceEvent>,
    #[serde(skip)]
    next_sequence: u64,
}

impl BranchProvenance {
    fn record(&mut self, kind: ProvenanceKind, detail: impl Into<String>) {
        self.next_sequence = self.next_sequence.saturating_add(1);
        self.events.push(ProvenanceEvent {
            sequence: self.next_sequence,
            kind,
            detail: detail.into(),
        });
    }

    fn json(&self) -> String {
        serde_json::to_string_pretty(self)
            .unwrap_or_else(|error| format!("could not serialize provenance: {error}"))
    }

    fn is_empty(&self) -> bool {
        self.events.is_empty()
    }
}

#[allow(clippy::too_many_arguments)]
fn start_branch_server(
    core: kinewright_project::operation_actor::Core,
    playback: Arc<dyn Playback>,
    analysis: Arc<dyn Analysis>,
    exporter: Arc<dyn Export>,
    project_path: ProjectPathHandle,
    incidents: IncidentLogHandle,
    exports: Option<kinewright_agent::export_queue::ExportQueue>,
    dialogue: Option<Arc<kinewright_media::SessionMedia>>,
) -> Result<McpServer, String> {
    let provider = dialogue.map(|media| {
        Arc::new(
            kinewright_agent::dialogue_measurements::CachedDialogueMeasurements::new(
                core.clone(),
                media,
            ),
        )
    });
    let server = if let Some(exports) = exports {
        McpServer::start_isolated_with_export_queue(
            core,
            playback,
            analysis,
            exports,
            project_path,
            incidents,
        )
    } else {
        McpServer::start_isolated_with_exporter_project_path_and_incidents(
            core,
            playback,
            analysis,
            exporter,
            project_path,
            incidents,
        )
    }
    .map_err(|error| error.to_string())?;
    if let Some(provider) = provider {
        server.install_dialogue_measurements(provider)?;
    }
    Ok(server)
}

impl AgentThread {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        live: &Core,
        name: impl Into<String>,
        harness: AgentHarnessChoice,
        chat: Vec<ChatEntry>,
        base_revision: TimelineRevision,
        base_document: &Arc<Document>,
        playback: &Arc<dyn Playback>,
        analysis: &Arc<dyn Analysis>,
        exporter: &Arc<dyn Export>,
        project_path: &ProjectPathHandle,
        incidents: &IncidentLogHandle,
        dialogue: Option<Arc<kinewright_media::SessionMedia>>,
    ) -> Result<Self, String> {
        Self::new_with_execution(
            live,
            name,
            harness,
            chat,
            base_revision,
            base_document,
            playback,
            analysis,
            exporter,
            project_path,
            incidents,
            dialogue,
            true,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn new_with_execution(
        live: &Core,
        name: impl Into<String>,
        harness: AgentHarnessChoice,
        mut chat: Vec<ChatEntry>,
        _base_revision: TimelineRevision,
        _base_document: &Arc<Document>,
        playback: &Arc<dyn Playback>,
        analysis: &Arc<dyn Analysis>,
        exporter: &Arc<dyn Export>,
        project_path: &ProjectPathHandle,
        incidents: &IncidentLogHandle,
        dialogue: Option<Arc<kinewright_media::SessionMedia>>,
        local_execution: bool,
        exports: Option<kinewright_agent::export_queue::ExportQueue>,
    ) -> Result<Self, String> {
        let name = name.into();
        let branch =
            TimelineBranch::fork(name.clone(), live, false).map_err(|error| error.to_string())?;
        let mcp_server = if local_execution {
            match start_branch_server(
                branch.core(),
                Arc::clone(playback),
                Arc::clone(analysis),
                Arc::clone(exporter),
                Arc::clone(project_path),
                Arc::clone(incidents),
                exports,
                dialogue,
            ) {
                Ok(server) => Some(server),
                Err(error) => {
                    chat.push(ChatEntry::Text(format!(
                        "Could not start this thread's Kinewright agent server: {error}"
                    )));
                    None
                }
            }
        } else {
            None
        };
        let confirmations = mcp_server.as_ref().map(McpServer::confirmations);
        Ok(Self {
            id: NEXT_THREAD_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            name,
            harness,
            session: None,
            received_decisions: false,
            host_chat: None,
            events: None,
            running: false,
            input: String::new(),
            usage: UsageAccumulator::default(),
            chat,
            branch,
            mcp_server,
            confirmations,
            pending_confirmations: Vec::new(),
            selected_operations: BTreeSet::new(),
            provenance: BranchProvenance::default(),
            branch_compare_noted: None,
            last_activity: Instant::now(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn replace_branch(
        &mut self,
        live: &Core,
        _base_revision: TimelineRevision,
        _base_document: Arc<Document>,
        playback: Arc<dyn Playback>,
        analysis: Arc<dyn Analysis>,
        exporter: Arc<dyn Export>,
        project_path: &ProjectPathHandle,
        incidents: &IncidentLogHandle,
        dialogue: Option<Arc<kinewright_media::SessionMedia>>,
        local_execution: bool,
        exports: Option<kinewright_agent::export_queue::ExportQueue>,
        retirement: &mut crate::retirement::RetirementGroup,
    ) -> Result<(), String> {
        if let Some(confirmations) = &self.confirmations {
            confirmations.reject_all("the agent branch was replaced");
        }
        self.pending_confirmations.clear();
        self.selected_operations.clear();
        let branch = TimelineBranch::fork(self.name.clone(), live, false)
            .map_err(|error| error.to_string())?;
        if !local_execution {
            if let Some(server) = self.mcp_server.take() {
                retirement.server(server);
            }
            self.confirmations = None;
            self.branch = branch;
            return Ok(());
        }
        let server = start_branch_server(
            branch.core(),
            playback,
            analysis,
            exporter,
            Arc::clone(project_path),
            Arc::clone(incidents),
            exports,
            dialogue,
        )?;
        self.confirmations = Some(server.confirmations());
        if let Some(old) = self.mcp_server.replace(server) {
            retirement.server(old);
        }
        self.branch = branch;
        Ok(())
    }
}

impl KinewrightApp {
    pub(crate) fn active_thread(&self) -> &AgentThread {
        let project_index = self.focused_project;
        &self.projects[project_index].threads[self.projects[project_index].active_thread]
    }

    pub(crate) fn active_thread_mut(&mut self) -> &mut AgentThread {
        let project_index = self.focused_project;
        let active_thread = self.projects[project_index].active_thread;
        &mut self.projects[project_index].threads[active_thread]
    }

    /// The model one harness's side of the picker effectively runs: the
    /// chosen one, else the CLI config's default - so "Default" offers that
    /// model's real efforts and tiers instead of a lowest-common-denominator
    /// set. Only Codex reports a config default today.
    fn harness_model_or_default(&self, harness: AgentHarnessChoice) -> Option<&str> {
        let state = &self.harness[harness.index()];
        state.model.as_deref().or(state.default_model.as_deref())
    }

    /// The remembered model, effort, and service tier for one harness.
    fn harness_choices(
        &self,
        harness: AgentHarnessChoice,
    ) -> (Option<String>, Option<String>, Option<String>) {
        let state = &self.harness[harness.index()];
        (
            state.model.clone(),
            state.effort.clone(),
            state.tier.clone(),
        )
    }

    /// Drain whatever the background probe thread has finished. Each arrival
    /// repaints once, so the provider cards and the pickers fill in without
    /// further interaction.
    fn pump_harness_updates(&mut self, ctx: &egui::Context) {
        let mut updated = false;
        if let Some(receiver) = &self.harness_update_rx {
            let mut pending = Vec::new();
            while let Ok(update) = receiver.try_recv() {
                pending.push(update);
                updated = true;
            }
            for update in pending {
                apply_harness_update(&mut self.harness, update);
            }
        }
        // The investigator settings section re-probes on open; those
        // deliveries arrive here too (IN2 §2.2 rule 7).
        for update in crate::investigator::drain_detection_refresh() {
            apply_harness_update(&mut self.harness, update);
            updated = true;
        }
        if updated {
            ctx.request_repaint();
        }
    }

    /// Whether the probe thread has reported on every harness.
    pub(crate) fn harness_detection_finished(&self) -> bool {
        self.harness.iter().all(|state| state.detected)
    }

    /// Restore one harness's remembered picks from persisted memory, and keep
    /// the effort/tier picks valid for the current model. Nothing is read
    /// before the catalog lands, so a slow CLI never wipes a remembered pick.
    fn restore_harness_choices(&mut self, ctx: &egui::Context, harness: AgentHarnessChoice) {
        let index = harness.index();
        if !self.harness[index].models_loaded {
            return;
        }
        if self.harness[index].model.is_none() {
            let models = &self.harness[index].models;
            let restored = restore_choice(ctx, harness.model_memory_id(), |id| {
                models.iter().any(|model| model.id == id)
            });
            self.harness[index].model = restored;
        }
        let effective = self.harness_model_or_default(harness).map(str::to_owned);
        let (efforts, tiers) = {
            let state = &self.harness[index];
            (
                effort_options(&state.models, effective.as_deref()),
                tier_options(&state.models, effective.as_deref()),
            )
        };
        if self.harness[index]
            .effort
            .as_deref()
            .is_some_and(|effort| !efforts.iter().any(|level| level == effort))
        {
            self.harness[index].effort = None;
        }
        if self.harness[index].effort.is_none() {
            self.harness[index].effort =
                restore_choice(ctx, harness.effort_memory_id(), |effort| {
                    efforts.iter().any(|level| level == effort)
                });
        }
        if self.harness[index]
            .tier
            .as_deref()
            .is_some_and(|tier| !tiers.iter().any(|offered| offered.id == tier))
        {
            self.harness[index].tier = None;
        }
        if self.harness[index].tier.is_none() {
            self.harness[index].tier = restore_choice(ctx, harness.tier_memory_id(), |id| {
                tiers.iter().any(|tier| tier.id == id)
            });
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn start_agent_turn(&mut self) {
        if self.submit_decision() {
            return;
        }
        let project_index = self.focused_project;
        let thread_index = self.projects[project_index].active_thread;
        let message = self.projects[project_index].threads[thread_index]
            .input
            .trim()
            .to_owned();
        if message.is_empty() || self.projects[project_index].threads[thread_index].running {
            return;
        }
        if self.projects[project_index].ja1_read_only() {
            self.status = self.projects[project_index]
                .ja1
                .as_ref()
                .filter(|attachment| attachment.manual_save_required())
                .map_or(
                    "Editing and agent producers are paused for this Studio context.",
                    crate::ja1_attachment::Ja1Attachment::manual_refusal_reason,
                )
                .into();
            return;
        }
        if self.projects[project_index].studio_host_client().is_some() {
            self.start_host_agent_turn(project_index, thread_index, message);
            return;
        }
        let refresh_branch = self.projects[project_index].threads[thread_index]
            .branch
            .compare()
            .is_ok_and(|comparison| {
                comparison.operations.is_empty()
                    && comparison.base_revision != self.projects[project_index].revision
            });
        if refresh_branch {
            self.stop_agent(thread_index);
            let revision = self.projects[project_index].revision;
            let document = Arc::clone(&self.projects[project_index].document);
            if !self.replace_agent_branch(project_index, thread_index, revision, document) {
                return;
            }
        }
        let Some(endpoint) = self.projects[project_index].threads[thread_index]
            .mcp_server
            .as_ref()
            .map(|server| server.endpoint().to_owned())
        else {
            // Appendix B row 34.
            self.note_label(
                LabelIncident::Agent,
                IncidentSubject::Agent,
                "The Kinewright agent server is unavailable",
            );
            return;
        };
        let harness = self.projects[project_index].threads[thread_index].harness;
        if self.harness[harness.index()].info.is_none() {
            // Appendix B row 35.
            self.note_label(
                LabelIncident::Agent,
                IncidentSubject::Agent,
                format!("{} is not installed on PATH", harness.label()),
            );
            return;
        }

        if self.projects[project_index].threads[thread_index]
            .session
            .is_none()
        {
            self.projects[project_index].threads[thread_index]
                .usage
                .reset_usage();
            let working_directory = self.projects[project_index]
                .project_path
                .as_deref()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .or_else(|| std::env::current_dir().ok());
            let (model, effort, service_tier) = self.harness_choices(harness);
            let config = SessionConfig {
                working_directory,
                model,
                effort,
                service_tier,
                max_turns: None,
                mcp_url: Some(endpoint),
                tool_names: Some(compact_tool_names()),
            };
            let session = harness_driver(harness.key()).map_or_else(
                || Err(AgentError::NotInstalled),
                |driver| driver.start_session(config),
            );
            match session {
                Ok(session) => {
                    self.projects[project_index].threads[thread_index].events =
                        Some(session.events());
                    self.projects[project_index].threads[thread_index].received_decisions = false;
                    self.projects[project_index].threads[thread_index].session = Some(session);
                }
                Err(error) => {
                    // Appendix B row 36.
                    self.note_label(
                        LabelIncident::Agent,
                        IncidentSubject::Agent,
                        start_failure_observed(harness.label(), &error),
                    );
                    return;
                }
            }
        }

        let project = &self.projects[project_index];
        let (context, has_decisions) =
            project.decision_context(project.threads[thread_index].received_decisions);
        let result = self.projects[project_index].threads[thread_index]
            .session
            .as_mut()
            .expect("agent session was initialized")
            .send_user_turn(message.clone(), &context);
        match result {
            Ok(()) => {
                let thread = &mut self.projects[project_index].threads[thread_index];
                thread.received_decisions = has_decisions;
                let first_user_message = !thread
                    .chat
                    .iter()
                    .any(|entry| matches!(entry, ChatEntry::User(_)));
                if first_user_message {
                    thread.name = thread_title(&message);
                }
                thread.chat.push(ChatEntry::User(message.clone()));
                thread.provenance.record(ProvenanceKind::Prompt, message);
                thread.input.clear();
                thread.running = true;
                thread.last_activity = Instant::now();
                self.status = format!("{} is editing the timeline", harness.label());
            }
            Err(error) => {
                // Appendix B row 37.
                self.note_label(
                    LabelIncident::Agent,
                    IncidentSubject::Agent,
                    format!("Could not send agent message: {error}"),
                );
            }
        }
    }

    fn start_host_agent_turn(
        &mut self,
        project_index: usize,
        thread_index: usize,
        message: String,
    ) {
        // C8 foreground snapshots are Save operations. C9 supplies unsaved manual streaming.
        if self.projects[project_index].edit_dirty() {
            self.status = "Save your current edit before starting this host agent session.".into();
            return;
        }
        let harness = self.projects[project_index].threads[thread_index].harness;
        let (model, effort, service_tier) = self.harness_choices(harness);
        let config = kinewright_agent::writer_host::HostSessionConfig {
            model,
            effort,
            service_tier,
            max_turns: None,
        };
        let client = self.projects[project_index]
            .studio_host_client()
            .expect("attached host");
        let _document = Arc::clone(&self.projects[project_index].document);
        let live = self.projects[project_index].core.clone();
        let thread = &mut self.projects[project_index].threads[thread_index];
        if let Some(chat) = &mut thread.host_chat {
            if let Err(error) = chat.send(message.clone()) {
                self.status = error;
                return;
            }
        } else {
            match TimelineBranch::fork(thread.name.clone(), &live, false) {
                Ok(branch) => thread.branch = branch,
                Err(error) => {
                    self.status = error.to_string();
                    return;
                }
            }
            thread.host_chat = Some(crate::ja1_chat::HostChat::start(
                client,
                harness.key().to_owned(),
                config,
                message.clone(),
            ));
            thread.usage.reset_usage();
        }
        let first = !thread
            .chat
            .iter()
            .any(|entry| matches!(entry, ChatEntry::User(_)));
        if first {
            thread.name = thread_title(&message);
        }
        thread.chat.push(ChatEntry::User(message.clone()));
        thread.provenance.record(ProvenanceKind::Prompt, message);
        thread.input.clear();
        thread.running = true;
        thread.last_activity = Instant::now();
        self.status = format!("{} is editing in the Studio host", harness.label());
    }

    /// Run one registry command: prompt commands expand into an agent turn;
    /// local commands act instantly and log themselves to the stream.
    fn run_slash_command(&mut self, command: &'static crate::slash::SlashCommand) {
        use crate::slash::SlashAction;
        if matches!(command.action, SlashAction::Decisions) {
            self.complete_decision();
            return;
        }
        self.active_thread_mut().input.clear();
        if let SlashAction::Prompt(template) = command.action {
            template.clone_into(&mut self.active_thread_mut().input);
            self.start_agent_turn();
            return;
        }
        self.active_thread_mut()
            .chat
            .push(ChatEntry::User(format!("/{}", command.name)));
        match command.action {
            SlashAction::Import => self.choose_media(),
            SlashAction::RemoveFillers => self.remove_filler_words(),
            SlashAction::AddCaptions => self.add_captions(),
            SlashAction::FreezeFrame => self.freeze_frame_at_playhead(),
            SlashAction::Record => self.open_record_dialog(),
            SlashAction::Export => self.open_export_dialog(),
            SlashAction::Settings => self.settings_open = true,
            SlashAction::Undo => self.undo(),
            SlashAction::Redo => self.redo(),
            SlashAction::Help => self
                .active_thread_mut()
                .chat
                .push(ChatEntry::Text(crate::slash::help_text())),
            SlashAction::Prompt(_) | SlashAction::Decisions => {}
        }
    }

    pub(crate) fn stop_agent(&mut self, thread_index: usize) {
        let project_index = self.focused_project;
        let Some(thread) = self.projects[project_index].threads.get_mut(thread_index) else {
            return;
        };
        if let Some(chat) = &thread.host_chat {
            chat.interrupt();
        }
        thread.host_chat = None;
        let had_session = thread.session.is_some();
        if let Some(session) = &mut thread.session {
            session.interrupt();
        }
        thread.session = None;
        thread.events = None;
        thread.running = false;
        if had_session && let Some(confirmations) = &thread.confirmations {
            confirmations.reject_all("the agent session was interrupted");
        }
        "Agent stopped".clone_into(&mut self.status);
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn exit_fix1_branch_action(&mut self, action: &str) {
        match action {
            "refresh" => {
                let revision = self.projects[0].revision;
                let document = Arc::clone(&self.projects[0].document);
                assert!(self.replace_agent_branch(0, 0, revision, document));
            }
            "apply" => self.merge_agent_branch(0, 0),
            "discard" => self.discard_agent_branch(0, 0),
            "close" => {
                self.add_agent_thread();
                self.close_agent_thread(0);
            }
            _ => unreachable!(),
        }
    }

    fn replace_agent_branch(
        &mut self,
        project_index: usize,
        thread_index: usize,
        revision: TimelineRevision,
        document: Arc<Document>,
    ) -> bool {
        let project_path = Arc::clone(&self.projects[project_index].agent_project_path);
        let incidents = Arc::clone(&self.projects[project_index].incidents);
        let local_execution = !self.projects[project_index].studio_host_managed();
        let ports = self.projects[project_index].branch_media();
        let exports = self.projects[project_index].exports.clone();
        let live = self.projects[project_index].core.clone();
        let result = self.projects[project_index].threads[thread_index].replace_branch(
            &live,
            revision,
            document,
            ports.playback,
            ports.analysis,
            ports.exporter,
            &project_path,
            &incidents,
            ports.session,
            local_execution,
            exports,
            &mut self.retirement,
        );
        if let Err(error) = result {
            // Appendix B row 38.
            self.note_label(LabelIncident::AgentBranch, IncidentSubject::Agent, error);
            false
        } else {
            if self.projects[project_index].exports.is_none() {
                self.projects[project_index].exports = self.projects[project_index].threads
                    [thread_index]
                    .mcp_server
                    .as_ref()
                    .and_then(McpServer::export_queue);
            }
            self.projects[project_index]
                .install_decision_reader(&self.projects[project_index].threads[thread_index]);
            let id = self.projects[project_index].threads[thread_index].id;
            self.projects[project_index]
                .retired_agent_threads
                .remove(&id);
            true
        }
    }

    fn record_applied_branch(
        &mut self,
        project_index: usize,
        thread_index: usize,
        before: &Document,
        after: &Document,
        summary: String,
    ) {
        if let Some(range) = crate::edit_diff::changed_project_range(before, after) {
            let cue = TimeCode(
                range
                    .start
                    .0
                    .saturating_sub(crate::app::review_preroll_frames(after.fps))
                    .max(0),
            );
            self.projects[project_index].threads[thread_index]
                .chat
                .push(ChatEntry::EditCard {
                    summary,
                    start: range.start,
                    end: range.end,
                    cue,
                });
            if project_index == self.focused_project {
                self.projects[project_index].set_main_position(TimeCode(
                    cue.0.min(after.duration.0.saturating_sub(1).max(0)),
                ));
            }
        } else {
            self.projects[project_index].threads[thread_index]
                .chat
                .push(ChatEntry::Text(summary));
        }
    }

    fn merge_agent_branch(&mut self, project_index: usize, thread_index: usize) {
        if self.projects[project_index].ja1_read_only()
            || self.projects[project_index]
                .retired_agent_threads
                .contains(&self.projects[project_index].threads[thread_index].id)
        {
            self.status = self.projects[project_index]
                .ja1
                .as_ref()
                .filter(|attachment| attachment.manual_save_required())
                .map_or(
                    "This agent branch belongs to the previous working edit or editing is read-only. Keep its work and return to that working branch before applying it.",
                    crate::ja1_attachment::Ja1Attachment::manual_refusal_reason,
                )
                .into();
            return;
        }
        self.stop_agent(thread_index);
        let branch = self.projects[project_index].threads[thread_index]
            .branch
            .clone();
        let live = self.projects[project_index].core.clone();
        let before = Arc::clone(&self.projects[project_index].document);
        match branch.merge_into(&live) {
            Ok(BranchApplyOutcome::Applied {
                revision,
                document,
                operation_count,
            }) => {
                self.projects[project_index].threads[thread_index]
                    .provenance
                    .record(
                        ProvenanceKind::Decision,
                        format!(
                            "merged {operation_count} operation(s) at live revision {revision}"
                        ),
                    );
                self.record_applied_branch(
                    project_index,
                    thread_index,
                    &before,
                    &document,
                    format!("Merged {operation_count} branch edit(s)"),
                );
                let _ = self.replace_agent_branch(
                    project_index,
                    thread_index,
                    revision,
                    Arc::clone(&document),
                );
                self.status = format!("Merged {operation_count} agent edits");
            }
            Ok(BranchApplyOutcome::NoChanges) => {
                "The agent branch has no edits".clone_into(&mut self.status);
            }
            // Appendix B row 39, the first of `IN1b` §5.7's three
            // log-bypassing sinks: the arm used to write a bare sentence into
            // `self.status` and nowhere else that could be counted. The
            // transcript entry **stays** — the chat is the thread's own record
            // — and `self.status` is now written by `note_incident`, not here.
            Ok(BranchApplyOutcome::Conflict { expected, actual }) => {
                let message = format!(
                    "Branch merge stopped: it was based on live revision {expected}, but live is now {actual}. Review and cherry-pick compatible operations or discard the branch."
                );
                self.projects[project_index].threads[thread_index]
                    .chat
                    .push(ChatEntry::Text(message));
                self.note_observation(IncidentObservation::revision_conflict(
                    IncidentSubject::Agent,
                    expected,
                    actual,
                ));
            }
            // Appendix B row 40: a `BatchError`, whose code and evidence core
            // resolves together — `Empty` is `edit_plan_rejected`, and
            // `OperationFailed` delegates to the inner rejection's family.
            Ok(BranchApplyOutcome::Rejected { operations, error }) => {
                let revision = self.projects[project_index].revision;
                let subject = crate::app::batch_incident_subject(&operations);
                let observation = crate::app::batch_observation(&error, subject, revision);
                self.stash_batch_refused(project_index, &observation, &operations);
                self.note_observation(observation);
            }
            // Appendix B row 41: a `BranchError`. `InvalidBase` delegates its
            // code to the inner rejection; the subject stays `Agent`, because
            // the operation the base was rejected for is not in scope here.
            Err(error) => {
                let revision = self.projects[project_index].revision;
                self.note_observation(error.incident_observation(IncidentSubject::Agent, revision));
            }
        }
    }

    fn cherry_pick_agent_branch(&mut self, project_index: usize, thread_index: usize) {
        self.stop_agent(thread_index);
        let branch = self.projects[project_index].threads[thread_index]
            .branch
            .clone();
        let comparison = match branch.compare() {
            Ok(comparison) => comparison,
            // Appendix B row 42.
            Err(error) => {
                let revision = self.projects[project_index].revision;
                self.note_observation(error.incident_observation(IncidentSubject::Agent, revision));
                return;
            }
        };
        let selected = self.projects[project_index].threads[thread_index]
            .selected_operations
            .iter()
            .copied()
            .collect::<Vec<_>>();
        let expected = self.projects[project_index].revision;
        let live = self.projects[project_index].core.clone();
        let before = Arc::clone(&self.projects[project_index].document);
        match branch.cherry_pick_into(&live, expected, &selected) {
            Ok(BranchApplyOutcome::Applied {
                revision,
                document,
                operation_count,
            }) => {
                let selected_set = selected.iter().copied().collect::<BTreeSet<_>>();
                let remaining = (1..=comparison.operations.len())
                    .filter(|index| !selected_set.contains(index))
                    .collect::<Vec<_>>();
                self.projects[project_index].threads[thread_index]
                    .provenance
                    .record(
                        ProvenanceKind::Decision,
                        format!("cherry-picked branch operations {selected:?} at {revision}"),
                    );
                self.record_applied_branch(
                    project_index,
                    thread_index,
                    &before,
                    &document,
                    format!("Cherry-picked {operation_count} branch edit(s)"),
                );
                if self.replace_agent_branch(
                    project_index,
                    thread_index,
                    revision,
                    Arc::clone(&document),
                ) && !remaining.is_empty()
                {
                    let valid = comparison.check_model_replay(&document, &remaining).is_ok()
                        && matches!(
                            self.projects[project_index].threads[thread_index]
                                .branch
                                .core()
                                .request(Command::DoBatchIfRevision {
                                    expected: TimelineRevision::default(),
                                    operations: remaining
                                        .into_iter()
                                        .map(|i| comparison.operations[i - 1].clone())
                                        .collect(),
                                }),
                            Ok(Event::DocumentChanged { .. })
                        );
                    if !valid {
                        self.projects[project_index].threads[thread_index]
                            .chat
                            .push(ChatEntry::Text(
                                "The selected edits were applied, but the remaining branch edits no longer form a valid plan on the new live cut. They were discarded."
                                    .to_owned(),
                            ));
                    }
                }
                self.status = format!("Cherry-picked {operation_count} agent edits");
            }
            Ok(BranchApplyOutcome::NoChanges) => {
                "Select at least one branch operation".clone_into(&mut self.status);
            }
            // Appendix B row 43, the second of `IN1b` §5.7's three sinks: the
            // arm wrote `self.status` and nothing else at all.
            Ok(BranchApplyOutcome::Conflict { expected, actual }) => {
                self.note_observation(IncidentObservation::revision_conflict(
                    IncidentSubject::Agent,
                    expected,
                    actual,
                ));
            }
            // Appendix B row 44.
            Ok(BranchApplyOutcome::Rejected { operations, error }) => {
                let revision = self.projects[project_index].revision;
                let subject = crate::app::batch_incident_subject(&operations);
                let observation = crate::app::batch_observation(&error, subject, revision);
                self.stash_batch_refused(project_index, &observation, &operations);
                self.note_observation(observation);
            }
            // Appendix B row 45.
            Err(error) => {
                let revision = self.projects[project_index].revision;
                self.note_observation(error.incident_observation(IncidentSubject::Agent, revision));
            }
        }
    }

    fn discard_agent_branch(&mut self, project_index: usize, thread_index: usize) {
        self.stop_agent(thread_index);
        let revision = self.projects[project_index].revision;
        let document = Arc::clone(&self.projects[project_index].document);
        let operation_count = self.projects[project_index].threads[thread_index]
            .branch
            .compare()
            .map_or(0, |comparison| comparison.operations.len());
        self.projects[project_index].threads[thread_index]
            .provenance
            .record(
                ProvenanceKind::Decision,
                format!("discarded {operation_count} branch operation(s)"),
            );
        if self.replace_agent_branch(project_index, thread_index, revision, document) {
            self.projects[project_index].threads[thread_index]
                .chat
                .push(ChatEntry::Text(format!(
                    "Discarded {operation_count} unmerged branch edit(s)."
                )));
            "Agent branch discarded".clone_into(&mut self.status);
        }
    }

    pub(crate) fn review_agent_branch(
        &mut self,
        ctx: &egui::Context,
        project_index: usize,
        thread_index: usize,
        document: Arc<Document>,
    ) {
        if document.duration <= TimeCode::ZERO {
            "The branch timeline is empty".clone_into(&mut self.status);
            return;
        }
        let at = TimeCode(
            self.projects[project_index]
                .main_position()
                .0
                .clamp(0, document.duration.0.saturating_sub(1)),
        );
        // Review B (UI blocking): the frame proof renders off the UI thread.
        // Re-review B D2: its reply binds only into the viewer it was asked
        // for (`branch_review_target`).
        self.branch_review_generation += 1;
        let request = BranchReview {
            generation: self.branch_review_generation,
            thread_id: self.projects[project_index].threads[thread_index].id,
            stamp: self.playback.stamp(),
            document: Arc::clone(&document),
        };
        let analysis = self.projects[project_index].analysis();
        self.off_ui(
            ctx,
            move || analysis.thumbnail_for_document(document, at, 1_280),
            move |app, ctx, result| {
                if let Some(target) = app.branch_review_target(&request) {
                    app.show_branch_frame(ctx, target, at, result);
                }
            },
        );
    }

    /// Where a branch-frame reply binds, if anywhere: its thread found by
    /// identity in the focused project (so the viewer is still the
    /// requester's), that thread's branch still at the document rendered, no
    /// transport call since (a newer image belongs in the viewer) and no
    /// newer review. Otherwise the reply is discarded.
    pub(crate) fn branch_review_target(&self, request: &BranchReview) -> Option<(usize, usize)> {
        let project_index = self.focused_project;
        let project = self.projects.get(project_index)?;
        let current = request.generation == self.branch_review_generation
            && self.playback.stamp() == request.stamp;
        if !current {
            return None;
        }
        let thread_index = (project.threads.iter()).position(|t| t.id == request.thread_id)?;
        let branch = project.threads[thread_index].branch.compare().ok()?;
        Arc::ptr_eq(&branch.document, &request.document).then_some((project_index, thread_index))
    }

    fn show_branch_frame(
        &mut self,
        ctx: &egui::Context,
        (project_index, thread_index): (usize, usize),
        at: TimeCode,
        result: Result<kinewright_core::RgbaImage, kinewright_core::MediaError>,
    ) {
        match result {
            Ok(frame) => {
                let image = egui::ColorImage::from_rgba_unmultiplied(
                    [frame.width as usize, frame.height as usize],
                    &frame.pixels,
                );
                // A branch thumbnail, not a transport frame: never acked.
                self.presenter.clear();
                if let Some(texture) = &mut self.texture {
                    texture.set(image, egui::TextureOptions::LINEAR);
                } else {
                    self.texture = Some(ctx.load_texture(
                        "kinewright-branch-preview",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
                self.projects[project_index].threads[thread_index]
                    .provenance
                    .record(
                        ProvenanceKind::Proof,
                        format!("reviewed branch frame {}", at.0),
                    );
                self.status = format!("Reviewing isolated branch frame {}", at.0);
            }
            // Appendix B row 46: the code comes from
            // `MediaError::recovery_code()` at run time.
            Err(error) => {
                let revision = self.projects[project_index].revision;
                self.note_observation(IncidentObservation::from_media_error(
                    &error,
                    IncidentSubject::Agent,
                    revision,
                ));
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn poll_agent(&mut self, ctx: &egui::Context) {
        for project in &mut self.projects {
            for thread in &mut project.threads {
                if let Some(confirmations) = &thread.confirmations {
                    thread
                        .pending_confirmations
                        .retain(|request| confirmations.is_pending(request.id));
                    thread
                        .pending_confirmations
                        .extend(confirmations.pending_requests());
                }
            }
        }
        let mut host_events = Vec::new();
        for (project_index, project) in self.projects.iter_mut().enumerate() {
            for (thread_index, thread) in project.threads.iter_mut().enumerate() {
                let Some(chat) = &mut thread.host_chat else {
                    continue;
                };
                match chat.poll() {
                    Ok(Some(status)) => {
                        thread.running = status.running;
                        if let Some(history) = status.history {
                            // Display-only shadow. Real commands and sessions remain in the host.
                            let branch = history.branch.clone();
                            let revision = history.revision;
                            let result = history
                                .validate(project.core.history_pool())
                                .map_err(|error| error.to_string())
                                .and_then(|snapshot| {
                                    kinewright_project::operation_actor::Core::open(
                                        snapshot, branch, revision,
                                    )
                                    .map_err(|error| error.to_string())
                                });
                            match result {
                                Ok(core) => {
                                    thread.branch =
                                        TimelineBranch::from_preview(thread.name.as_str(), core)
                                            .map_err(|error| error.to_string())
                                            .unwrap_or_else(|_| thread.branch.clone());
                                }
                                Err(error) => {
                                    project.retired_agent_threads.insert(thread.id);
                                    thread.chat.push(ChatEntry::Text(format!("The host preview could not be installed: {error}. Its session continues in the host.")));
                                }
                            }
                        }

                        for event in status.events {
                            let event = match event.kind.as_str() {
                                "done" => AgentEvent::Done,
                                "error" => AgentEvent::Error(event.text),
                                "tool_call" => {
                                    let (name, arguments) = event
                                        .text
                                        .split_once(": ")
                                        .unwrap_or(("host tool", &event.text));
                                    AgentEvent::ToolCall {
                                        name: name.to_owned(),
                                        arguments: arguments.to_owned(),
                                    }
                                }
                                "tool_result" => {
                                    let (name, result) = event
                                        .text
                                        .split_once(": ")
                                        .unwrap_or(("host tool", &event.text));
                                    AgentEvent::ToolResult {
                                        name: name.to_owned(),
                                        result: result.to_owned(),
                                    }
                                }
                                _ => AgentEvent::Text(event.text),
                            };
                            host_events.push((project_index, thread_index, event));
                        }
                        if status.overflowed {
                            thread.chat.push(ChatEntry::Text(
                                "Some earlier host events exceeded the bounded display buffer."
                                    .into(),
                            ));
                        }
                    }
                    Ok(None) => {}
                    Err(error) => {
                        thread.running = false;
                        thread.chat.push(ChatEntry::Text(error.message));
                        if error.retention_lost
                            && let Some(attachment) = &mut project.ja1
                        {
                            attachment.operation_panicked();
                        }
                    }
                }
            }
        }
        let mut events = self
            .projects
            .iter()
            .enumerate()
            .flat_map(|(project_index, project)| {
                project
                    .threads
                    .iter()
                    .enumerate()
                    .flat_map(move |(thread_index, thread)| {
                        thread.events.as_ref().map_or_else(Vec::new, |receiver| {
                            receiver
                                .try_iter()
                                .map(move |event| (project_index, thread_index, event))
                                .collect::<Vec<_>>()
                        })
                    })
            })
            .collect::<Vec<_>>();
        events.extend(host_events);
        for (project_index, thread_index, event) in events {
            let thread = &mut self.projects[project_index].threads[thread_index];
            thread.usage.record(&event);
            thread.last_activity = Instant::now();
            match event {
                AgentEvent::Text(text) => {
                    self.projects[project_index].threads[thread_index]
                        .chat
                        .push(ChatEntry::Text(text));
                }
                AgentEvent::Error(error) => {
                    let (entry, observed) =
                        agent_error_display(&self.projects[project_index].name, &error);
                    self.projects[project_index].threads[thread_index]
                        .chat
                        .push(entry);
                    // Appendix B row 47.
                    self.note_label(LabelIncident::Agent, IncidentSubject::Agent, observed);
                }
                AgentEvent::ToolCall { name, arguments } => {
                    let kind = if name == "get_frame_at" || name.contains("storyboard") {
                        ProvenanceKind::Proof
                    } else if name.starts_with("get_") {
                        ProvenanceKind::Inspection
                    } else {
                        ProvenanceKind::OperationSnapshot
                    };
                    self.projects[project_index].threads[thread_index]
                        .provenance
                        .record(kind, format!("{name}: {arguments}"));
                    self.projects[project_index].threads[thread_index]
                        .chat
                        .push(ChatEntry::ToolCall { name, arguments });
                }
                AgentEvent::ToolResult { name, result } => {
                    self.projects[project_index].threads[thread_index]
                        .provenance
                        .record(ProvenanceKind::ToolResult, format!("{name}: {result}"));
                    self.projects[project_index].threads[thread_index]
                        .chat
                        .push(ChatEntry::ToolResult { name, result });
                }
                AgentEvent::Cost {
                    input_tokens,
                    cached_input_tokens,
                    output_tokens,
                    reasoning_output_tokens,
                    ..
                } => self.projects[project_index].threads[thread_index]
                    .chat
                    .push(ChatEntry::Cost {
                        input_tokens,
                        cached_input_tokens,
                        output_tokens,
                        reasoning_output_tokens,
                    }),
                AgentEvent::Usage(_) => {}
                AgentEvent::Done => {
                    let thread = &mut self.projects[project_index].threads[thread_index];
                    thread.running = false;
                    if let Ok(comparison) = thread.branch.compare() {
                        let detail = serde_json::to_string(&*comparison.operations)
                            .unwrap_or_else(|error| error.to_string());
                        thread
                            .provenance
                            .record(ProvenanceKind::OperationSnapshot, detail);
                        let qa = qa_document(&comparison.document);
                        let detail =
                            serde_json::to_string(&qa).unwrap_or_else(|error| error.to_string());
                        thread.provenance.record(ProvenanceKind::Qa, detail);
                    }
                    if project_index == self.focused_project {
                        "Agent turn finished".clone_into(&mut self.status);
                    }
                }
            }
        }
        if self
            .projects
            .iter()
            .any(|project| project.threads.iter().any(|thread| thread.running))
        {
            ctx.request_repaint_after(Duration::from_millis(30));
        }
    }

    fn add_agent_thread(&mut self) {
        let project_index = self.focused_project;
        let harness = self.active_thread().harness;
        let next_number = self.projects[project_index].next_thread_number;
        self.projects[project_index].next_thread_number = self.projects[project_index]
            .next_thread_number
            .saturating_add(1);
        let base_revision = self.projects[project_index].revision;
        let base_document = Arc::clone(&self.projects[project_index].document);
        let project_path = Arc::clone(&self.projects[project_index].agent_project_path);
        let incidents = Arc::clone(&self.projects[project_index].incidents);
        let local_execution = !self.projects[project_index].studio_host_managed();
        let ports = self.projects[project_index].branch_media();
        let thread = AgentThread::new_with_execution(
            &self.projects[project_index].core,
            format!("Thread {next_number}"),
            harness,
            Vec::new(),
            base_revision,
            &base_document,
            &ports.playback,
            &ports.analysis,
            &ports.exporter,
            &project_path,
            &incidents,
            ports.session,
            local_execution,
            self.projects[project_index].exports.clone(),
        );
        let Ok(thread) = thread else {
            // Appendix B row 48.
            self.note_label(
                LabelIncident::AgentBranch,
                IncidentSubject::Agent,
                "Could not create an isolated agent branch",
            );
            return;
        };
        if self.projects[project_index].exports.is_none() {
            self.projects[project_index].exports =
                thread.mcp_server.as_ref().and_then(McpServer::export_queue);
        }
        self.projects[project_index].install_decision_reader(&thread);
        self.projects[project_index].threads.push(thread);
        self.projects[project_index].active_thread = self.projects[project_index].threads.len() - 1;
    }

    fn close_agent_thread(&mut self, thread_index: usize) {
        let project_index = self.focused_project;
        if self.projects[project_index].threads.len() <= 1
            || thread_index >= self.projects[project_index].threads.len()
        {
            return;
        }
        let next_active = index_after_close(
            self.projects[project_index].active_thread,
            thread_index,
            self.projects[project_index].threads.len(),
        );
        if self.projects[project_index].threads[thread_index]
            .host_chat
            .is_some()
        {
            self.projects[project_index].threads[thread_index].host_chat = None;
            self.projects[project_index].threads[thread_index].running = false;
        } else {
            self.stop_agent(thread_index);
        }
        let mut thread = self.projects[project_index].threads.remove(thread_index);
        if let Some(server) = thread.mcp_server.take() {
            self.retirement.server(server);
        }
        self.projects[project_index].active_thread = next_active;
    }

    // The two-level rail is one immediate-mode render pass with deferred click actions.
    #[allow(clippy::too_many_lines)]
    pub(crate) fn thread_rail(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            if ui.small_button("+ New project").clicked() {
                self.new_project();
            }
            if ui.small_button("+ New thread").clicked() {
                self.add_agent_thread();
                let project = self.focused();
                let composer_id =
                    egui::Id::new(("agent-composer", project.id, project.active_thread));
                ui.ctx()
                    .memory_mut(|memory| memory.request_focus(composer_id));
            }
        });
        ui.add_space(space::ONE);

        egui::Panel::bottom("rail-settings")
            .frame(egui::Frame::new().inner_margin(egui::Margin::same(theme::margin(space::ONE))))
            .show_separator_line(false)
            .show(ui, |ui| {
                let button = egui::Button::image_and_text(
                    Icon::Settings.image(size::ICON_SM),
                    egui::RichText::new("Settings")
                        .size(type_size::CAPTION)
                        .color(color::TEXT_MUTED),
                )
                .image_tint_follows_text_color(true)
                .fill(egui::Color32::TRANSPARENT);
                if ui.add(button).clicked() {
                    self.settings_open = true;
                }
            });

        let mut focus_project = None;
        let mut close_project = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                for project_index in 0..self.projects.len() {
                    let project = &self.projects[project_index];
                    let project_id = project.id;
                    let focused = project_index == self.focused_project;
                    let display_name = project.display_name();
                    let running = project.threads.iter().any(|thread| thread.running);
                    let confirms = project
                        .threads
                        .iter()
                        .any(|thread| !thread.pending_confirmations.is_empty());
                    let can_close_project = self.projects.len() > 1;
                    let collapsed_caption = background_project_caption(project);
                    let mut close_clicked = false;
                    let frame = egui::Frame::new()
                        .fill(if focused {
                            color::SURFACE
                        } else {
                            egui::Color32::TRANSPARENT
                        })
                        .corner_radius(radius::XS)
                        .inner_margin(egui::Margin::same(theme::margin(space::ONE)))
                        .show(ui, |ui| {
                            ui.allocate_ui_with_layout(
                                egui::vec2(ui.available_width(), size::ICON_SM + space::ONE),
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if can_close_project
                                        && ui
                                            .small_button("×")
                                            .on_hover_text("Close project")
                                            .clicked()
                                    {
                                        close_clicked = true;
                                    }
                                    if confirms {
                                        ui.label(theme::caps_label(
                                            "CONFIRM",
                                            color::STATUS_WARNING,
                                        ));
                                    }
                                    if running {
                                        ui.label(theme::caps_label("RUNNING", color::ACCENT));
                                    }
                                    ui.with_layout(
                                        egui::Layout::left_to_right(egui::Align::Center),
                                        |ui| {
                                            ui.add(
                                                egui::Label::new(
                                                    egui::RichText::new(display_name)
                                                        .font(theme::semibold(type_size::BODY)),
                                                )
                                                .truncate(),
                                            );
                                        },
                                    );
                                },
                            );
                            if !focused {
                                ui.add(
                                    egui::Label::new(
                                        egui::RichText::new(collapsed_caption)
                                            .size(type_size::CAPTION)
                                            .color(color::TEXT_MUTED),
                                    )
                                    .truncate(),
                                );
                            }
                        });
                    let response = ui.interact(
                        frame.response.rect,
                        ui.make_persistent_id(("project-row", project_id)),
                        egui::Sense::click(),
                    );
                    if close_clicked {
                        close_project = Some(project_index);
                    } else if response.clicked() {
                        focus_project = Some(project_index);
                    }
                    if focused {
                        self.focused_thread_rows(ui, project_index);
                    }
                    ui.add_space(space::ONE);
                }
            });

        if let Some(index) = close_project {
            self.request_close_project(index);
        } else if let Some(index) = focus_project
            && (index == self.focused_project || !self.refuse_unkept_voice(self.focused_project))
        {
            self.focus_project(index);
        }
    }

    fn focused_thread_rows(&mut self, ui: &mut egui::Ui, project_index: usize) {
        let fps = self.projects[project_index].document.fps;
        let can_close = self.projects[project_index].threads.len() > 1;
        let project_id = self.projects[project_index].id;
        let active_thread = self.projects[project_index].active_thread;
        let mut focus_thread = None;
        let mut close_thread = None;
        ui.scope(|ui| {
            for (index, thread) in self.projects[project_index].threads.iter().enumerate() {
                match show_thread_row(
                    ui,
                    thread,
                    project_id,
                    index,
                    index == active_thread,
                    can_close,
                    fps,
                ) {
                    ThreadRowAction::Close => close_thread = Some(index),
                    ThreadRowAction::Focus => focus_thread = Some(index),
                    ThreadRowAction::None => {}
                }
                ui.add_space(space::ONE_HALF);
            }
        });

        let mut import_media = false;
        egui::Frame::new()
            .outer_margin(egui::Margin {
                left: theme::margin(space::THREE),
                ..egui::Margin::ZERO
            })
            .show(ui, |ui| {
                let button = egui::Button::image_and_text(
                    Icon::Import.image(size::ICON_SM),
                    egui::RichText::new("Import media")
                        .size(type_size::CAPTION)
                        .color(color::TEXT_MUTED),
                )
                .image_tint_follows_text_color(true)
                .fill(egui::Color32::TRANSPARENT);
                if ui
                    .add(button)
                    .on_hover_text("Import a clip into this project (or drop a file anywhere)")
                    .clicked()
                {
                    import_media = true;
                }
            });
        if import_media {
            self.choose_media();
        }

        if let Some(index) = close_thread {
            self.close_agent_thread(index);
        } else if let Some(index) = focus_thread {
            self.projects[project_index].active_thread = index;
        }
    }

    #[allow(clippy::too_many_lines)]
    pub(crate) fn branch_review_panel(
        &mut self,
        ui: &mut egui::Ui,
        project_index: usize,
        thread_index: usize,
    ) {
        let comparison = match self.projects[project_index].threads[thread_index]
            .branch
            .compare()
        {
            Ok(comparison) => {
                // Site 6's edge clears on success: a later failure is a new
                // episode and notes again (`IN2B` §7 rule 3).
                self.projects[project_index].threads[thread_index].branch_compare_noted = None;
                comparison
            }
            Err(error) => {
                ui.colored_label(color::STATUS_DANGER, format!("Branch unavailable: {error}"));
                let revision = self.focused().revision;
                let compared: Result<BranchComparison, BranchError> = Err(error);
                let thread = &mut self.projects[project_index].threads[thread_index];
                let (observation, next) = chat_panel_observation(
                    thread.branch_compare_noted.as_ref(),
                    &compared,
                    revision,
                );
                thread.branch_compare_noted = next;
                if let Some(observation) = observation {
                    self.note_observation(observation);
                }
                return;
            }
        };
        let provenance_empty = self.projects[project_index].threads[thread_index]
            .provenance
            .is_empty();
        if comparison.operations.is_empty() && provenance_empty {
            return;
        }
        let live_revision = self.projects[project_index].revision;
        let running = self.projects[project_index].threads[thread_index].running;
        let operation_summaries = comparison
            .operations
            .iter()
            .map(crate::app::operation_status)
            .collect::<Vec<_>>();
        let qa = qa_document(&comparison.document);
        let mut action = None;
        let card = egui::Frame::new()
            .fill(color::SURFACE_RAISED)
            .stroke(egui::Stroke::new(1.0, color::ACCENT_DIM_BORDER))
            .corner_radius(radius::MD)
            .inner_margin(egui::Margin::same(theme::margin(space::TWO)))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(theme::caps_label("ISOLATED BRANCH", color::ACCENT));
                    ui.label(
                        egui::RichText::new(format!(
                            "{} edit(s) · base r{} · branch r{}",
                            comparison.operations.len(),
                            comparison.base_revision,
                            comparison.branch_revision,
                        ))
                        .size(type_size::MICRO)
                        .color(color::TEXT_MUTED),
                    );
                });
                let full_merge = comparison.requires_full_merge();
                let on_base = comparison.base_revision == live_revision;
                if full_merge {
                    let message = if on_base {
                        "Use Merge all to keep motion tracks and their keys together."
                    } else {
                        "Live edits have changed. Recreate the motion track edits on the latest revision."
                    };
                    ui.colored_label(color::STATUS_WARNING, message);
                } else if !on_base {
                    ui.colored_label(
                        color::STATUS_WARNING,
                        format!(
                            "Live moved to r{live_revision}. Merge-all will remain blocked by revision safety; select compatible edits to cherry-pick."
                        ),
                    );
                }
                if !on_base && !full_merge && !self.projects[project_index].document.motion_tracks.is_empty() {
                    ui.weak("Cherry-picks that remove a live saved track or one of its links will be refused.");
                }
                ui.label(
                    egui::RichText::new(format!(
                        "QA Â· {} error(s) Â· {} warning(s) Â· {} note(s)",
                        qa.count(QaSeverity::Error),
                        qa.count(QaSeverity::Warning),
                        qa.count(QaSeverity::Info),
                    ))
                    .size(type_size::MICRO)
                    .color(if qa.export_ready() {
                        color::STATUS_SUCCESS
                    } else {
                        color::STATUS_DANGER
                    }),
                );
                if !qa.issues.is_empty() {
                    egui::CollapsingHeader::new("QA details").show(ui, |ui| {
                        for issue in &qa.issues {
                            ui.label(format!(
                                "{:?} Â· {} Â· {}",
                                issue.severity, issue.code, issue.message
                            ));
                        }
                    });
                }
                if !operation_summaries.is_empty() {
                    egui::CollapsingHeader::new("Review operations")
                        .default_open(true)
                        .show(ui, |ui| {
                            for (offset, summary) in operation_summaries.iter().enumerate() {
                                let index = offset + 1;
                                let mut selected = self.projects[project_index].threads
                                    [thread_index]
                                    .selected_operations
                                    .contains(&index);
                                if ui
                                    .add_enabled(!full_merge, egui::Checkbox::new(&mut selected, format!("{index}. {summary}")))
                                    .changed()
                                {
                                    if selected {
                                        self.projects[project_index].threads[thread_index]
                                            .selected_operations
                                            .insert(index);
                                    } else {
                                        self.projects[project_index].threads[thread_index]
                                            .selected_operations
                                            .remove(&index);
                                    }
                                }
                            }
                        });
                }
                ui.horizontal_wrapped(|ui| {
                    if self.branch_play_button(ui, thread_index, &comparison, !running && !comparison.operations.is_empty()) {
                        action = Some(BranchReviewAction::Compare);
                    }
                    if ui
                        .add_enabled(
                            !running && comparison.document.duration > TimeCode::ZERO,
                            egui::Button::new("Review frame"),
                        )
                        .on_hover_text("Render this branch at the live playhead without changing live playback")
                        .clicked()
                    {
                        action = Some(BranchReviewAction::Review(Arc::clone(
                            &comparison.document,
                        )));
                    }
                    if ui
                        .add_enabled(
                            !running && !comparison.operations.is_empty() && (!full_merge || on_base),
                            egui::Button::new("Merge all"),
                        )
                        .clicked()
                    {
                        action = Some(BranchReviewAction::Merge);
                    }
                    let selected_count = self.projects[project_index].threads[thread_index]
                        .selected_operations
                        .len();
                    if ui
                        .add_enabled(
                            !running && !full_merge && selected_count > 0,
                            egui::Button::new(format!("Cherry-pick {selected_count}")),
                        )
                        .clicked()
                    {
                        action = Some(BranchReviewAction::CherryPick);
                    }
                    if ui
                        .add_enabled(
                            !running && !comparison.operations.is_empty(),
                            egui::Button::new("Discard"),
                        )
                        .clicked()
                    {
                        action = Some(BranchReviewAction::Discard);
                    }
                });
                if !provenance_empty {
                    egui::CollapsingHeader::new("Provenance")
                        .id_salt(("branch-provenance", project_index, thread_index))
                        .show(ui, |ui| {
                            ui.label(
                                egui::RichText::new(
                                    self.projects[project_index].threads[thread_index]
                                        .provenance
                                        .json(),
                                )
                                .font(theme::code_font())
                                .color(color::TEXT_SECONDARY),
                            );
                        });
                }
            });
        theme::paint_raised_lighting(ui.painter(), card.response.rect, radius::px(radius::MD));
        ui.add_space(space::ONE);

        match action {
            Some(BranchReviewAction::Compare) => {
                self.compare_branch(ui.ctx(), thread_index, &comparison);
            }
            Some(BranchReviewAction::Review(document)) => {
                self.review_agent_branch(ui.ctx(), project_index, thread_index, document);
            }
            Some(BranchReviewAction::Merge) => {
                self.merge_agent_branch(project_index, thread_index);
            }
            Some(BranchReviewAction::CherryPick) => {
                self.cherry_pick_agent_branch(project_index, thread_index);
            }
            Some(BranchReviewAction::Discard) => {
                self.discard_agent_branch(project_index, thread_index);
            }
            None => {}
        }
    }

    // The agent panel is one ordered immediate-mode UI pass over session and confirmation state.
    #[allow(clippy::too_many_lines, clippy::cast_precision_loss)]
    pub(crate) fn agent_panel(&mut self, ui: &mut egui::Ui) {
        let project_index = self.focused_project;
        let project_id = self.projects[project_index].id;
        let active_thread = self.projects[project_index].active_thread;
        self.pump_harness_updates(ui.ctx());
        let ready_harnesses = AgentHarnessChoice::ALL
            .into_iter()
            .filter(|harness| {
                self.harness[harness.index()].info.is_some()
                    && crate::settings_ui::provider_enabled(ui.ctx(), *harness)
            })
            .collect::<Vec<_>>();
        if !self.projects[project_index].threads[active_thread].running
            && self.projects[project_index].threads[active_thread]
                .session
                .is_none()
        {
            if let [only] = ready_harnesses.as_slice() {
                self.projects[project_index].threads[active_thread].harness = *only;
            } else if ready_harnesses.len() > 1 {
                let remembered = ui.ctx().data_mut(|data| {
                    data.get_persisted::<String>(egui::Id::new(AGENT_HARNESS_MEMORY_ID))
                });
                if let Some(remembered) =
                    remembered.and_then(|key| AgentHarnessChoice::from_key(&key))
                    && ready_harnesses.contains(&remembered)
                {
                    self.projects[project_index].threads[active_thread].harness = remembered;
                }
            }
            for harness in AgentHarnessChoice::ALL {
                self.restore_harness_choices(ui.ctx(), harness);
            }
        }
        let any_harness = !ready_harnesses.is_empty();

        if !any_harness {
            let any_installed = self.harness.iter().any(|state| state.info.is_some());
            let detecting = !self.harness_detection_finished();
            chat_frame(color::SURFACE).show(ui, |ui| {
                if detecting {
                    ui.label("Looking for installed agent CLIs…");
                } else if any_installed {
                    ui.label("Every provider is switched off.");
                    if ui.button("Open Settings").clicked() {
                        self.settings_open = true;
                    }
                } else {
                    for harness in AgentHarnessChoice::ALL {
                        harness_row(
                            ui,
                            harness.brand_icon(),
                            harness.label(),
                            self.harness[harness.index()].info.as_ref(),
                        );
                    }
                    ui.separator();
                    ui.label("Install and authenticate a supported agent CLI to use chat.");
                    for harness in AgentHarnessChoice::ALL {
                        ui.hyperlink_to(
                            format!("Install {}", harness.label()),
                            harness.install_url(),
                        );
                    }
                }
            });
            ui.add_space(space::ONE);
        }

        let harness = self.projects[project_index].threads[active_thread].harness;
        let selected_info = self.harness[harness.index()].info.as_ref();
        let selected_available = ready_harnesses.contains(&harness);
        // Owned summary so the composer row can render it while self mutates.
        let harness_summary = selected_info.map(harness_summary);
        let harness_hover = harness_summary.map(|summary| {
            harness
                .sandbox_notice()
                .map_or(summary.clone(), |notice| format!("{summary}\n{notice}"))
        });

        let mut confirmation_decision = None;
        for request in &self.projects[project_index].threads[active_thread].pending_confirmations {
            let card = egui::Frame::new()
                .fill(color::SURFACE_RAISED)
                .stroke(egui::Stroke::new(1.0, color::STATUS_WARNING))
                .corner_radius(radius::MD)
                .inner_margin(egui::Margin::same(theme::margin(space::TWO)))
                .show(ui, |ui| {
                    ui.label(theme::caps_label(
                        "AGENT CONFIRMATION REQUIRED",
                        color::STATUS_WARNING,
                    ));
                    ui.label(
                        egui::RichText::new(&request.tool_name)
                            .font(theme::semibold(type_size::BODY)),
                    );
                    ui.label(&request.description);
                    ui.horizontal(|ui| {
                        if ui
                            .add(
                                egui::Button::new("Approve")
                                    .fill(color::ACCENT_WASH)
                                    .stroke(egui::Stroke::new(1.0, color::ACCENT_DIM_BORDER)),
                            )
                            .clicked()
                        {
                            confirmation_decision = Some((request.id, true));
                        }
                        if ui
                            .add(egui::Button::new("Reject").fill(color::SURFACE_ACTIVE))
                            .clicked()
                        {
                            confirmation_decision = Some((request.id, false));
                        }
                    });
                });
            theme::paint_raised_lighting(ui.painter(), card.response.rect, radius::px(radius::MD));
        }
        if let Some((id, approve)) = confirmation_decision
            && let Some(confirmations) =
                &self.projects[project_index].threads[active_thread].confirmations
        {
            let resolved = if approve {
                confirmations.approve(id)
            } else {
                confirmations.reject(id, "rejected by user")
            };
            if resolved {
                self.projects[project_index].threads[active_thread]
                    .pending_confirmations
                    .retain(|request| request.id != id);
                let thread = &mut self.projects[project_index].threads[active_thread];
                thread.provenance.record(
                    ProvenanceKind::Approval,
                    if approve { "approved" } else { "rejected" },
                );
                thread.chat.push(ChatEntry::Text(if approve {
                    "Approved destructive edit.".to_owned()
                } else {
                    "Rejected destructive edit.".to_owned()
                }));
            }
        }

        self.branch_review_panel(ui, project_index, active_thread);

        let mut card_action: Option<EditCardAction> = None;
        let matches = crate::slash::matching_commands(
            &self.projects[project_index].threads[active_thread].input,
        );
        let reserve_id =
            egui::Id::new(("composer-reserve", project_id, active_thread, matches.len()));
        let composer_reserve = ui
            .ctx()
            .data(|data| data.get_temp::<f32>(reserve_id))
            .unwrap_or_else(|| {
                let suggestions = if matches.is_empty() {
                    0.0
                } else {
                    32.0 * matches.len() as f32 + 32.0
                };
                148.0 + suggestions
            });
        let stream_height = (ui.available_height() - composer_reserve).max(96.0);
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .stick_to_bottom(true)
            .max_height(stream_height)
            .min_scrolled_height(stream_height)
            .show(ui, |ui| {
                let fps = self.projects[project_index].document.fps;
                let chat = &self.projects[project_index].threads[active_thread].chat;
                if chat.len() <= 1 && !matches!(chat.last(), Some(ChatEntry::Decisions(_))) {
                    ui.add_space((stream_height * 0.5 - 64.0).max(0.0));
                    ui.vertical_centered(|ui| {
                        ui.add(Icon::Filmstrip.image(36.0).tint(color::TEXT_MUTED));
                        ui.add_space(space::TWO);
                        ui.label(
                            egui::RichText::new("Drop a clip anywhere")
                                .font(theme::semibold(type_size::HEADING))
                                .color(color::TEXT_SECONDARY),
                        );
                        ui.add_space(space::HALF);
                        ui.colored_label(color::TEXT_MUTED, "or /import - then describe your edit");
                    });
                    return;
                }
                let mut index = 0;
                while index < chat.len() {
                    if is_activity(&chat[index]) {
                        let group_start = index;
                        while index < chat.len() && is_activity(&chat[index]) {
                            index += 1;
                        }
                        let entries = &chat[group_start..index];
                        egui::CollapsingHeader::new(
                            egui::RichText::new(activity_summary(entries, fps))
                                .size(type_size::CAPTION)
                                .color(color::TEXT_SECONDARY),
                        )
                        .id_salt(("activity", project_id, active_thread, group_start))
                        .default_open(false)
                        .show(ui, |ui| {
                            for (offset, entry) in entries.iter().enumerate() {
                                render_stream_entry(
                                    ui,
                                    entry,
                                    group_start + offset,
                                    fps,
                                    &mut card_action,
                                );
                                ui.add_space(space::ONE_HALF);
                            }
                        });
                    } else {
                        render_stream_entry(ui, &chat[index], index, fps, &mut card_action);
                        index += 1;
                    }
                    ui.add_space(space::ONE_HALF);
                }
            });
        match card_action {
            Some(EditCardAction::Review(cue)) => {
                // The edit is on the main timeline.
                self.leave_shots();
                self.seek_to(cue);
                self.play_program_from(self.projects[project_index].position);
            }
            Some(EditCardAction::Undo) => self.undo(),
            None => {}
        }
        let composer_block_top = ui.cursor().top();
        // Slash suggestions float directly above the composer while typing.
        let mut run_command: Option<&'static crate::slash::SlashCommand> = None;
        if !matches.is_empty() {
            let slash = chat_frame(color::SURFACE_RAISED).show(ui, |ui| {
                for command in &matches {
                    let label = format!("/{}", command.name);
                    ui.horizontal(|ui| {
                        let suggestion = ui.small_button(&label);
                        crate::mixer_ui::record_strip_rect("slash-suggestion", suggestion.rect);
                        if suggestion.clicked() {
                            run_command = Some(*command);
                        }
                        ui.colored_label(
                            color::TEXT_MUTED,
                            egui::RichText::new(command.description).size(type_size::CAPTION),
                        );
                    });
                }
            });
            theme::paint_raised_lighting(ui.painter(), slash.response.rect, radius::px(radius::MD));
        }
        ui.add_space(space::ONE);
        let composer_id = egui::Id::new(("agent-composer", project_id, active_thread));
        let composer_focused = ui.ctx().memory(|memory| memory.has_focus(composer_id));
        let input_frame = egui::Frame::new()
            .fill(color::SURFACE)
            .corner_radius(egui::CornerRadius {
                nw: 6,
                ne: 6,
                sw: 0,
                se: 0,
            })
            .inner_margin(egui::Margin {
                left: theme::margin(space::TWO),
                right: theme::margin(space::TWO),
                top: theme::margin(space::TWO),
                bottom: theme::margin(space::ONE),
            })
            .show(ui, |ui| {
                ui.add_enabled(
                    !self.projects[project_index].threads[active_thread].running,
                    composer_edit(&mut self.projects[project_index].threads[active_thread].input)
                        .id(composer_id)
                        .desired_rows(3)
                        .frame(egui::Frame::NONE)
                        .hint_text("Describe an edit, or / for commands"),
                )
            });
        let input_response = input_frame.inner;
        crate::mixer_ui::record_strip_rect("agent-composer", input_response.rect);
        if composer_entered(&input_response) {
            // This frame may have changed the text since the suggestions were listed.
            let input = &self.projects[project_index].threads[active_thread].input;
            let suggested = crate::slash::matching_commands(input);
            match suggested.first() {
                Some(first) if decisions::command(input).is_none() => run_command = Some(first),
                _ => self.start_agent_turn(),
            }
        }
        if let Some(command) = run_command {
            self.run_slash_command(command);
        }
        ui.add_space(-ui.spacing().item_spacing.y);
        let controls_bg = ui.painter().add(egui::Shape::Noop);
        let controls_row = ui.horizontal_wrapped(|ui| {
            ui.set_max_width(ui.available_width() - f32::from(theme::margin(space::TWO)));
            ui.add_space(f32::from(theme::margin(space::TWO)));
            if ready_harnesses.len() > 1 {
                let before = self.projects[project_index].threads[active_thread].harness;
                let mut choice = before;
                let icon = ui.add(before.brand_icon().image(size::ICON_SM));
                if let Some(hover) = &harness_hover {
                    icon.on_hover_text(hover);
                }
                ui.add_enabled_ui(
                    !self.projects[project_index].threads[active_thread].running,
                    |ui| {
                        egui::ComboBox::from_id_salt((
                            "composer-harness",
                            project_id,
                            active_thread,
                        ))
                        .selected_text(choice.label())
                        .show_ui(ui, |ui| {
                            for harness in &ready_harnesses {
                                ui.horizontal(|ui| {
                                    ui.add(harness.brand_icon().image(size::ICON_SM));
                                    ui.selectable_value(&mut choice, *harness, harness.label());
                                });
                            }
                        });
                    },
                );
                if before != choice {
                    self.stop_agent(active_thread);
                    self.projects[project_index].threads[active_thread].harness = choice;
                    ui.ctx().data_mut(|data| {
                        data.insert_persisted(
                            egui::Id::new(AGENT_HARNESS_MEMORY_ID),
                            choice.key().to_owned(),
                        );
                    });
                }
            } else if any_harness {
                let icon = ui.add(
                    self.projects[project_index].threads[active_thread]
                        .harness
                        .brand_icon()
                        .image(size::ICON_SM),
                );
                if let Some(hover) = &harness_hover {
                    icon.on_hover_text(hover);
                }
                ui.colored_label(
                    color::TEXT_SECONDARY,
                    self.projects[project_index].threads[active_thread]
                        .harness
                        .label(),
                );
            }
            if selected_available {
                let running = self.projects[project_index].threads[active_thread].running;
                let composer_harness = self.projects[project_index].threads[active_thread].harness;
                let state = &mut self.harness[composer_harness.index()];
                let models = &state.models;
                let choice = &mut state.model;
                let memory_id = composer_harness.model_memory_id();
                if !models.is_empty() {
                    let before = choice.clone();
                    let selected_text = choice
                        .as_deref()
                        .map_or("Model", |id| {
                            models
                                .iter()
                                .find(|model| model.id == id)
                                .map_or(id, |model| model.label.as_str())
                        })
                        .to_owned();
                    ui.add_enabled_ui(!running, |ui| {
                        egui::ComboBox::from_id_salt((
                            "composer-model",
                            project_id,
                            active_thread,
                            composer_harness.key(),
                        ))
                        .selected_text(selected_text)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(choice, None, "Default");
                            for model in models {
                                ui.selectable_value(choice, Some(model.id.clone()), &model.label);
                            }
                        });
                    });
                    let changed = *choice != before;
                    let persisted = choice.clone().unwrap_or_default();
                    if changed {
                        self.stop_agent(active_thread);
                        ui.ctx().data_mut(|data| {
                            data.insert_persisted(egui::Id::new(memory_id), persisted);
                        });
                    }
                }
            }
            if selected_available {
                let running = self.projects[project_index].threads[active_thread].running;
                let composer_harness = self.projects[project_index].threads[active_thread].harness;
                let state = &mut self.harness[composer_harness.index()];
                let options = effort_options(
                    &state.models,
                    state.model.as_deref().or(state.default_model.as_deref()),
                );
                let choice = &mut state.effort;
                let memory_id = composer_harness.effort_memory_id();
                if !options.is_empty() {
                    let before = choice.clone();
                    let selected_text = choice.as_deref().unwrap_or("Effort").to_owned();
                    ui.add_enabled_ui(!running, |ui| {
                        egui::ComboBox::from_id_salt((
                            "composer-effort",
                            project_id,
                            active_thread,
                            composer_harness.key(),
                        ))
                        .selected_text(selected_text)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(choice, None, "Default");
                            for effort in &options {
                                ui.selectable_value(choice, Some(effort.clone()), effort);
                            }
                        });
                    });
                    let changed = *choice != before;
                    let persisted = choice.clone().unwrap_or_default();
                    if changed {
                        self.stop_agent(active_thread);
                        ui.ctx().data_mut(|data| {
                            data.insert_persisted(egui::Id::new(memory_id), persisted);
                        });
                    }
                }
            }
            if selected_available {
                let running = self.projects[project_index].threads[active_thread].running;
                let composer_harness = self.projects[project_index].threads[active_thread].harness;
                let state = &mut self.harness[composer_harness.index()];
                let options = tier_options(
                    &state.models,
                    state.model.as_deref().or(state.default_model.as_deref()),
                );
                let choice = &mut state.tier;
                let memory_id = composer_harness.tier_memory_id();
                if !options.is_empty() {
                    let before = choice.clone();
                    let selected_text = choice
                        .as_deref()
                        .map_or("Speed", |id| {
                            options
                                .iter()
                                .find(|tier| tier.id == id)
                                .map_or(id, |tier| tier.name.as_str())
                        })
                        .to_owned();
                    ui.add_enabled_ui(!running, |ui| {
                        egui::ComboBox::from_id_salt((
                            "composer-tier",
                            project_id,
                            active_thread,
                            composer_harness.key(),
                        ))
                        .selected_text(selected_text)
                        .show_ui(ui, |ui| {
                            ui.selectable_value(choice, None, "Standard");
                            for tier in &options {
                                ui.selectable_value(choice, Some(tier.id.clone()), &tier.name);
                            }
                        });
                    });
                    let changed = *choice != before;
                    let persisted = choice.clone().unwrap_or_default();
                    if changed {
                        self.stop_agent(active_thread);
                        ui.ctx().data_mut(|data| {
                            data.insert_persisted(egui::Id::new(memory_id), persisted);
                        });
                    }
                }
            }
            if harness_hover.is_none() {
                ui.colored_label(
                    color::STATUS_DANGER,
                    format!(
                        "{} not found on PATH",
                        self.projects[project_index].threads[active_thread]
                            .harness
                            .label()
                    ),
                );
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let running = self.projects[project_index].threads[active_thread].running;
                if running {
                    if ui
                        .add(
                            egui::Button::image(Icon::Stop.image(size::ICON_MD))
                                .image_tint_follows_text_color(true)
                                .fill(color::SURFACE_RAISED),
                        )
                        .on_hover_text("Stop this thread")
                        .clicked()
                    {
                        self.stop_agent(active_thread);
                    }
                    ui.label(theme::caps_label("RUNNING", color::ACCENT));
                } else {
                    let thread = &self.projects[project_index].threads[active_thread];
                    let can_send = decisions::command(&thread.input).is_some()
                        || (!thread.input.trim().is_empty()
                            && selected_available
                            && thread.mcp_server.is_some());
                    let send = ui
                        .add_enabled(
                            can_send,
                            egui::Button::image(Icon::Send.image(size::ICON_MD))
                                .image_tint_follows_text_color(true)
                                .fill(color::ACCENT_WASH)
                                .stroke(egui::Stroke::new(1.0, color::ACCENT_DIM_BORDER)),
                        )
                        .on_hover_text("Send (Enter)");
                    crate::mixer_ui::record_strip_rect("agent-send", send.rect);
                    if send.clicked() {
                        self.start_agent_turn();
                    }
                }
                let usage = &self.projects[project_index].threads[active_thread].usage;
                if usage.input > 0 || usage.output > 0 {
                    let cache = (usage.cached_input > 0)
                        .then(|| format!(" · {} cached", usage.cached_input));
                    ui.colored_label(
                        color::TEXT_MUTED,
                        egui::RichText::new(format!(
                            "{} in / {} out{}",
                            usage.input,
                            usage.output,
                            cache.as_deref().unwrap_or_default()
                        ))
                        .size(type_size::MICRO),
                    );
                }
            });
        });
        let mut controls_rect = controls_row
            .response
            .rect
            .expand2(egui::vec2(0.0, f32::from(theme::margin(space::ONE_HALF))));
        controls_rect.min.x = input_frame.response.rect.min.x;
        controls_rect.max.x = input_frame.response.rect.max.x;
        ui.painter().set(
            controls_bg,
            egui::Shape::rect_filled(
                controls_rect,
                egui::CornerRadius {
                    nw: 0,
                    ne: 0,
                    sw: 6,
                    se: 6,
                },
                color::SURFACE,
            ),
        );
        if composer_focused {
            ui.painter().rect_stroke(
                input_frame.response.rect.union(controls_rect),
                radius::MD,
                theme::input_stroke(true),
                egui::StrokeKind::Outside,
            );
        }
        let composer_block_height = ui.cursor().top() - composer_block_top;
        ui.ctx()
            .data_mut(|data| data.insert_temp(reserve_id, composer_block_height));
    }
}

fn thread_title(message: &str) -> String {
    truncate_text(message.trim(), 32)
}

fn latest_activity_snippet(chat: &[ChatEntry], fps: kinewright_core::Rational) -> String {
    let end = chat
        .iter()
        .rposition(|entry| !matches!(entry, ChatEntry::Decisions(_)))
        .map_or(0, |index| index + 1);
    let chat = &chat[..end];
    let Some(latest) = chat.last() else {
        return "New session".to_owned();
    };
    if is_activity(latest) {
        let start = chat
            .iter()
            .rposition(|entry| !is_activity(entry))
            .map_or(0, |index| index + 1);
        return activity_summary(&chat[start..], fps);
    }
    let (ChatEntry::User(text) | ChatEntry::Text(text)) = latest else {
        return "New session".to_owned();
    };
    let one_line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_text(&one_line, 40)
}

fn background_project_caption(project: &ProjectSession) -> String {
    let activity = project
        .threads
        .iter()
        .filter(|thread| thread.running)
        .max_by_key(|thread| thread.last_activity)
        .map_or_else(
            || "idle".to_owned(),
            |thread| latest_activity_snippet(&thread.chat, project.document.fps),
        );
    let count = project.threads.len();
    format!(
        "{count} thread{} · {activity}",
        if count == 1 { "" } else { "s" }
    )
}

fn truncate_text(value: &str, maximum_chars: usize) -> String {
    if value.chars().count() <= maximum_chars {
        return value.to_owned();
    }
    if maximum_chars == 0 {
        return String::new();
    }
    let mut truncated = value
        .chars()
        .take(maximum_chars.saturating_sub(1))
        .collect::<String>();
    truncated.push('…');
    truncated
}

/// Whether a stream entry is machine activity (collapsed into a dropdown)
/// rather than a first-class message.
fn is_activity(entry: &ChatEntry) -> bool {
    matches!(
        entry,
        ChatEntry::ToolCall { .. }
            | ChatEntry::ToolResult { .. }
            | ChatEntry::Cost { .. }
            | ChatEntry::EditCard { .. }
    )
}

/// The collapsed group's header: the latest step, updating as work lands,
/// with a step count once the run grows.
fn activity_summary(entries: &[ChatEntry], fps: kinewright_core::Rational) -> String {
    let steps = entries
        .iter()
        .filter(|entry| {
            matches!(
                entry,
                ChatEntry::ToolCall { .. } | ChatEntry::EditCard { .. }
            )
        })
        .count();
    let latest = entries
        .iter()
        .rev()
        .find_map(|entry| match entry {
            ChatEntry::EditCard { start, end, .. } => Some(format!(
                "Edited {} – {}",
                crate::timeline_ui::format_timecode(*start, fps),
                crate::timeline_ui::format_timecode(*end, fps),
            )),
            ChatEntry::ToolResult { name, .. } => Some(format!("Ran {name}")),
            ChatEntry::ToolCall { name, .. } => Some(format!("Running {name}")),
            _ => None,
        })
        .unwrap_or_else(|| "Working".to_owned());
    if steps > 1 {
        format!("{latest} · {steps} steps")
    } else {
        latest
    }
}

/// One stream entry, rendered the same whether it stands alone or sits
/// inside a collapsed activity group.
#[allow(clippy::too_many_lines)]
pub(crate) fn render_stream_entry(
    ui: &mut egui::Ui,
    entry: &ChatEntry,
    salt: usize,
    fps: kinewright_core::Rational,
    card_action: &mut Option<EditCardAction>,
) {
    match entry {
        ChatEntry::User(text) => {
            let card = chat_frame(color::SURFACE_RAISED).show(ui, |ui| {
                ui.label(theme::caps_label("YOU", color::TEXT_SECONDARY));
                ui.label(text);
            });
            theme::paint_raised_lighting(ui.painter(), card.response.rect, radius::px(radius::MD));
        }
        ChatEntry::Text(text) => {
            ui.label(theme::caps_label("AGENT", color::TEXT_SECONDARY));
            ui.label(text);
        }
        ChatEntry::Decisions(result) => {
            ui.label(theme::caps_label("DECISIONS", color::TEXT_SECONDARY));
            match result {
                Ok(text) => ui.label(text),
                Err(reason) => ui.colored_label(color::STATUS_DANGER, reason),
            };
        }
        ChatEntry::ToolCall { name, arguments } => {
            let card = chat_frame(color::SURFACE_RAISED).show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(Icon::Waveform.image(size::ICON_SM).tint(color::TEXT_MUTED));
                    ui.label(theme::caps_prefix(
                        "TOOL",
                        &format!(" · {name}"),
                        color::TEXT_SECONDARY,
                    ));
                });
                ui.label(
                    egui::RichText::new(summarize(arguments, 180))
                        .font(theme::code_font())
                        .color(color::TEXT_SECONDARY),
                );
            });
            theme::paint_raised_lighting(ui.painter(), card.response.rect, radius::px(radius::MD));
        }
        ChatEntry::ToolResult { name, result } => {
            chat_frame(color::SURFACE).show(ui, |ui| {
                egui::CollapsingHeader::new(theme::caps_prefix(
                    "RESULT",
                    &format!(" · {name}"),
                    color::TEXT_SECONDARY,
                ))
                .id_salt(("agent-result", salt))
                .show(ui, |ui| {
                    ui.label(
                        egui::RichText::new(summarize(result, 500))
                            .font(theme::code_font())
                            .color(color::TEXT_SECONDARY),
                    );
                });
            });
        }
        ChatEntry::Cost {
            input_tokens,
            cached_input_tokens,
            output_tokens,
            reasoning_output_tokens,
        } => {
            let cache = cached_input_tokens
                .filter(|tokens| *tokens > 0)
                .map(|tokens| format!(" / {tokens} cached input"))
                .unwrap_or_default();
            let reasoning = reasoning_output_tokens
                .filter(|tokens| *tokens > 0)
                .map(|tokens| format!(" / {tokens} reasoning"))
                .unwrap_or_default();
            ui.colored_label(
                color::TEXT_MUTED,
                egui::RichText::new(format!(
                    "{input_tokens} input{cache} / {output_tokens} output{reasoning} tokens"
                ))
                .size(type_size::MICRO),
            );
        }
        ChatEntry::EditCard {
            summary,
            start,
            end,
            cue,
        } => {
            let card = chat_frame(color::SURFACE_RAISED).show(ui, |ui| {
                ui.label(theme::caps_label("EDIT", color::TEXT_SECONDARY));
                ui.label(summary);
                ui.horizontal(|ui| {
                    if ui
                        .small_button("Review")
                        .on_hover_text("Play the changed span with a two-second lead-in")
                        .clicked()
                    {
                        *card_action = Some(EditCardAction::Review(*cue));
                    }
                    if ui
                        .small_button("Undo")
                        .on_hover_text("Revert this edit")
                        .clicked()
                    {
                        *card_action = Some(EditCardAction::Undo);
                    }
                    ui.label(
                        egui::RichText::new(format!(
                            "{} – {}",
                            crate::timeline_ui::format_timecode(*start, fps),
                            crate::timeline_ui::format_timecode(*end, fps),
                        ))
                        .font(theme::code_font())
                        .color(color::TEXT_MUTED),
                    );
                });
            });
            theme::paint_raised_lighting(ui.painter(), card.response.rect, radius::px(radius::MD));
        }
    }
}

enum ThreadRowAction {
    None,
    Focus,
    Close,
}

fn show_thread_row(
    ui: &mut egui::Ui,
    thread: &AgentThread,
    project_id: u64,
    index: usize,
    active: bool,
    can_close: bool,
    fps: kinewright_core::Rational,
) -> ThreadRowAction {
    let mut close_clicked = false;
    let frame = egui::Frame::new()
        .fill(if active {
            color::SURFACE
        } else {
            egui::Color32::TRANSPARENT
        })
        .corner_radius(radius::XS)
        .outer_margin(egui::Margin {
            left: theme::margin(space::THREE),
            ..egui::Margin::ZERO
        })
        .inner_margin(egui::Margin::same(theme::margin(space::ONE)))
        .show(ui, |ui| {
            ui.allocate_ui_with_layout(
                egui::vec2(ui.available_width(), size::ICON_SM + space::ONE),
                egui::Layout::right_to_left(egui::Align::Center),
                |ui| {
                    if can_close && ui.small_button("×").on_hover_text("Close thread").clicked() {
                        close_clicked = true;
                    }
                    if thread.running {
                        ui.label(theme::caps_label("RUNNING", color::ACCENT));
                    }
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(thread.harness.brand_icon().image(size::ICON_SM));
                        ui.add(
                            egui::Label::new(
                                egui::RichText::new(&thread.name)
                                    .font(theme::semibold(type_size::BODY)),
                            )
                            .truncate(),
                        );
                    });
                },
            );
            ui.add(
                egui::Label::new(
                    egui::RichText::new(latest_activity_snippet(&thread.chat, fps))
                        .size(type_size::CAPTION)
                        .color(color::TEXT_MUTED),
                )
                .truncate(),
            );
        });
    let row_response = ui.interact(
        frame.response.rect,
        ui.make_persistent_id(("thread-row", project_id, index)),
        egui::Sense::click(),
    );
    if close_clicked {
        ThreadRowAction::Close
    } else if row_response.clicked() {
        ThreadRowAction::Focus
    } else {
        ThreadRowAction::None
    }
}

/// A remembered choice survives only while it is still on offer.
fn restore_choice(
    ctx: &egui::Context,
    memory_id: &str,
    is_valid: impl Fn(&str) -> bool,
) -> Option<String> {
    ctx.data_mut(|data| data.get_persisted::<String>(egui::Id::new(memory_id)))
        .filter(|id| is_valid(id))
}

/// The effort levels valid for the chosen model - or, when the model is the
/// CLI's (unknown) default, the levels every model in the catalog supports.
fn effort_options(models: &[kinewright_agent::ModelChoice], model: Option<&str>) -> Vec<String> {
    match model {
        Some(id) => models
            .iter()
            .find(|model| model.id == id)
            .map(|model| model.efforts.clone())
            .unwrap_or_default(),
        None => kinewright_agent::common_efforts(models),
    }
}

/// The service tiers valid for the chosen model, same default-model rule as
/// `effort_options`. Empty for providers without tiers, hiding the picker.
fn tier_options(
    models: &[kinewright_agent::ModelChoice],
    model: Option<&str>,
) -> Vec<kinewright_agent::ServiceTier> {
    match model {
        Some(id) => models
            .iter()
            .find(|model| model.id == id)
            .map(|model| model.tiers.clone())
            .unwrap_or_default(),
        None => kinewright_agent::common_tiers(models),
    }
}

/// Stream containers are borderless fills (M25): the surface ladder carries
/// hierarchy, and outlines are reserved for floating popups and alerts.
fn chat_frame(fill: egui::Color32) -> egui::Frame {
    egui::Frame::new()
        .fill(fill)
        .corner_radius(radius::MD)
        .inner_margin(egui::Margin::same(theme::margin(space::TWO)))
}

fn harness_row(ui: &mut egui::Ui, icon: Icon, name: &str, info: Option<&HarnessInfo>) {
    ui.horizontal(|ui| {
        ui.add(icon.image(size::ICON_SM));
        if let Some(info) = info {
            ui.colored_label(color::STATUS_SUCCESS, "●");
            ui.label(format!(
                "{name} {}",
                info.version.as_deref().unwrap_or("(version unknown)")
            ));
        } else {
            ui.colored_label(color::TEXT_MUTED, "○");
            ui.colored_label(color::TEXT_MUTED, format!("{name} not detected"));
        }
    });
    if let Some(info) = info {
        let tier = info
            .subscription_tier
            .as_ref()
            .map(|tier| format!(" · {tier}"))
            .unwrap_or_default();
        ui.small(format!(
            "{} · {}{tier}",
            info.executable.display(),
            authentication_label(info.authentication)
        ));
    }
}

pub(crate) fn authentication_label(authentication: AuthenticationStatus) -> &'static str {
    match authentication {
        AuthenticationStatus::Authenticated => "authenticated",
        AuthenticationStatus::Unauthenticated => "not authenticated",
        AuthenticationStatus::Unknown => "authentication unknown",
    }
}

fn summarize(value: &str, maximum_chars: usize) -> String {
    let mut summary = value.chars().take(maximum_chars).collect::<String>();
    if value.chars().count() > maximum_chars {
        summary.push('…');
    }
    summary
}

/// The composer's one-line harness summary. Every field is already reduced
/// to a version token, an enum or a fixed tier label (C5 fix 6).
fn harness_summary(info: &kinewright_core::HarnessInfo) -> String {
    let version = info.version.as_deref().map_or("version unknown", |value| {
        value.split_whitespace().next().unwrap_or(value)
    });
    let tier = info
        .subscription_tier
        .as_ref()
        .map(|tier| format!(" · {tier}"))
        .unwrap_or_default();
    format!(
        "{} · {}{tier}",
        version,
        authentication_label(info.authentication)
    )
}

/// The incident text when a harness session could not start.
fn start_failure_observed(label: &str, error: &AgentError) -> String {
    format!("Could not start {label}: {error}")
}

/// The chat line and incident text for an agent error event. The adapters
/// put no provider-written stderr into the event (C5 fix 5), so neither
/// carries provider bytes.
fn agent_error_display(project_name: &str, error: &str) -> (ChatEntry, String) {
    (
        ChatEntry::Text(error.to_owned()),
        format!("{project_name}: {error}"),
    )
}

#[cfg(test)]
pub(crate) use tests::listen;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graphic_copy_ui::tests::Bench;
    use crossbeam_channel::{Receiver, Sender, unbounded};
    use kinewright_core::HarnessId;
    use std::path::PathBuf;

    /// An agent session that only notes what it was sent.
    struct Listener {
        sent: Sender<(String, String)>,
        events: Receiver<AgentEvent>,
    }

    impl AgentSession for Listener {
        fn send_user_message(&mut self, text: String) -> Result<(), AgentError> {
            self.send_user_turn(text, "")
        }

        fn send_user_turn(&mut self, text: String, context: &str) -> Result<(), AgentError> {
            self.sent.send((text, context.to_owned())).unwrap();
            Ok(())
        }

        fn events(&self) -> Receiver<AgentEvent> {
            self.events.clone()
        }

        fn interrupt(&mut self) {}
    }

    /// Connects an installed agent, so only the composer can hold a command back.
    pub(crate) fn listen(bench: &mut Bench) -> Receiver<(String, String)> {
        let harness = bench.app.active_thread().harness;
        bench.app.harness[harness.index()].info = Some(HarnessInfo {
            id: HarnessId(harness.key().into()),
            executable: PathBuf::from("listener"),
            version: None,
            authentication: AuthenticationStatus::Authenticated,
            subscription_tier: None,
        });
        let (sent, heard) = unbounded();
        bench.app.active_thread_mut().session = Some(Box::new(Listener {
            sent,
            events: unbounded().1,
        }));
        heard
    }

    /// C5 fix 6: what the app shows and records from every detection probe
    /// carries no provider bytes, whichever stream the provider wrote to.
    #[test]
    fn s4b_c5_fix6_ui_and_incidents_show_no_probe_bytes() {
        use kinewright_agent::detection_probe_witness::{PROBE_SECRET, detection_probe_witness};
        for witness in detection_probe_witness() {
            let mode = witness.mode;
            for info in &witness.infos {
                let summary = harness_summary(info);
                assert!(
                    !summary.contains(PROBE_SECRET),
                    "C5_FIX6_PROBE_BYTES_IN_UI {mode} {summary}"
                );
            }
            let refusal = witness.codex_refusal.expect("C5_FIX6_CODEX_REFUSED");
            let observed = start_failure_observed("Codex", &refusal);
            assert!(
                !observed.contains(PROBE_SECRET),
                "C5_FIX6_PROBE_BYTES_IN_INCIDENT {mode} {observed}"
            );
            assert_eq!(
                observed,
                "Could not start Codex: agent driver is unavailable: Codex 0.146.0 is older than the supported 0.147.0"
            );
        }
    }

    /// C5 fix 5: the chat line and incident text for each direct adapter's
    /// failed turn carry no provider stderr.
    #[test]
    fn s4b_c5_fix5_chat_shows_no_provider_stderr() {
        use kinewright_agent::adapter_stderr_witness::{
            ADAPTER_STDERR_SECRET, adapter_stderr_witness,
        };
        let secret = ADAPTER_STDERR_SECRET.split_once('=').unwrap().1;
        let mut shown = 0;
        for (adapter, events) in adapter_stderr_witness() {
            for event in events {
                let AgentEvent::Error(error) = event else {
                    continue;
                };
                let (entry, observed) = agent_error_display("fixture project", &error);
                let ChatEntry::Text(text) = entry else {
                    panic!("C5_FIX5_CHAT_ENTRY {adapter}");
                };
                assert!(
                    !text.contains(secret),
                    "C5_FIX5_STDERR_IN_CHAT {adapter} {text}"
                );
                assert!(
                    !observed.contains(secret),
                    "C5_FIX5_STDERR_IN_INCIDENT {adapter} {observed}"
                );
                shown += 1;
            }
        }
        assert!(shown >= 3, "C5_FIX5_CHAT_SAW_ERRORS {shown}");
    }

    #[test]
    fn cost_events_accumulate_token_usage() {
        let mut usage = UsageAccumulator::default();
        let events = [
            AgentEvent::Cost {
                input_tokens: 100,
                cached_input_tokens: Some(80),
                cache_creation_input_tokens: Some(5),
                output_tokens: 20,
                reasoning_output_tokens: Some(12),
                cost_usd: Some(0.02),
            },
            AgentEvent::Text("not a cost".to_owned()),
            AgentEvent::Cost {
                input_tokens: 50,
                cached_input_tokens: None,
                cache_creation_input_tokens: None,
                output_tokens: 10,
                reasoning_output_tokens: None,
                cost_usd: None,
            },
            AgentEvent::Cost {
                input_tokens: 75,
                cached_input_tokens: Some(60),
                cache_creation_input_tokens: Some(3),
                output_tokens: 15,
                reasoning_output_tokens: Some(7),
                cost_usd: Some(0.03),
            },
        ];
        for event in &events {
            usage.record(event);
        }
        assert_eq!(usage.input, 225);
        assert_eq!(usage.cached_input, 140);
        assert_eq!(usage.output, 45);
        assert_eq!(usage.reasoning_output, 19);
        usage.reset_usage();
        assert_eq!(usage.input, 0);
        assert_eq!(usage.cached_input, 0);
        assert_eq!(usage.output, 0);
        assert_eq!(usage.reasoning_output, 0);
    }

    #[test]
    fn messages_are_not_activity_but_tool_traffic_and_edits_are() {
        assert!(!is_activity(&ChatEntry::User("cut it".to_owned())));
        assert!(!is_activity(&ChatEntry::Text("done".to_owned())));
        assert!(is_activity(&ChatEntry::ToolCall {
            name: "split_clip".to_owned(),
            arguments: "{}".to_owned(),
        }));
        assert!(is_activity(&ChatEntry::EditCard {
            summary: "Split clip".to_owned(),
            start: TimeCode(0),
            end: TimeCode(10),
            cue: TimeCode(0),
        }));
    }

    #[test]
    fn activity_headers_show_the_latest_step_and_count() {
        let fps = kinewright_core::Rational::new(30, 1).unwrap();
        let call = |name: &str| ChatEntry::ToolCall {
            name: name.to_owned(),
            arguments: "{}".to_owned(),
        };
        let result = |name: &str| ChatEntry::ToolResult {
            name: name.to_owned(),
            result: "ok".to_owned(),
        };
        // An in-flight call reads as running; a finished one as ran.
        assert_eq!(
            activity_summary(&[call("get_timeline_state")], fps),
            "Running get_timeline_state"
        );
        assert_eq!(
            activity_summary(
                &[call("get_timeline_state"), result("get_timeline_state")],
                fps
            ),
            "Ran get_timeline_state"
        );
        // The newest edit wins the header, and steps count calls plus edits.
        let entries = [
            call("split_clip"),
            result("split_clip"),
            ChatEntry::EditCard {
                summary: "Split clip".to_owned(),
                start: TimeCode(60),
                end: TimeCode(120),
                cue: TimeCode(0),
            },
        ];
        assert_eq!(
            activity_summary(&entries, fps),
            "Edited 00:00:02:00 – 00:00:04:00 · 2 steps"
        );
    }

    #[test]
    fn thread_titles_truncate_to_32_characters_on_a_char_boundary() {
        assert_eq!(thread_title("  Cut the intro  "), "Cut the intro");
        let long = "é".repeat(33);
        let title = thread_title(&long);
        assert_eq!(title.chars().count(), 32);
        assert_eq!(title, format!("{}…", "é".repeat(31)));
    }

    #[test]
    fn closing_a_thread_keeps_or_moves_focus_predictably() {
        assert_eq!(index_after_close(2, 0, 4), 1);
        assert_eq!(index_after_close(1, 1, 4), 1);
        assert_eq!(index_after_close(3, 3, 4), 2);
        assert_eq!(index_after_close(0, 2, 4), 0);
    }

    #[test]
    fn latest_activity_snippets_cover_empty_messages_and_machine_runs() {
        let fps = kinewright_core::Rational::new(30, 1).unwrap();
        assert_eq!(latest_activity_snippet(&[], fps), "New session");
        assert_eq!(
            latest_activity_snippet(
                &[ChatEntry::Text(
                    "A message with\nnewlines and   uneven spacing".to_owned()
                )],
                fps
            ),
            "A message with newlines and uneven spac…"
        );
        let chat = [
            ChatEntry::User("Do the edit".to_owned()),
            ChatEntry::ToolCall {
                name: "split_clip".to_owned(),
                arguments: "{}".to_owned(),
            },
            ChatEntry::ToolResult {
                name: "split_clip".to_owned(),
                result: "ok".to_owned(),
            },
        ];
        assert_eq!(latest_activity_snippet(&chat, fps), "Ran split_clip");
    }

    /// The picker, the agent crate's registry and the per-harness state
    /// array on the app used to be three independent hard-coded tens. This
    /// pins them to one another: a harness added to one and not the others
    /// fails here rather than panicking on an out-of-range index at runtime.
    #[test]
    fn the_harness_picker_matches_the_agent_crate_registry() {
        assert_eq!(AgentHarnessChoice::ALL.len(), HARNESS_COUNT);
        assert_eq!(
            AgentHarnessChoice::ALL
                .iter()
                .map(|harness| harness.key())
                .collect::<Vec<_>>(),
            kinewright_agent::HARNESS_KEYS,
            "the picker order and the registry disagree"
        );
        // `KinewrightApp::harness` is declared `[HarnessUiState;
        // HARNESS_COUNT]`, so the array width is the same fact, checked by
        // the compiler; what needs checking here is the index mapping.
        for (position, harness) in AgentHarnessChoice::ALL.into_iter().enumerate() {
            // `index` addresses that array, so it must be a bijection onto
            // its range.
            assert_eq!(harness.index(), position, "{} is misindexed", harness.key());
            assert_eq!(AgentHarnessChoice::from_key(harness.key()), Some(harness));
            assert!(
                kinewright_agent::harness_driver(harness.key()).is_some(),
                "{} has no driver",
                harness.key()
            );
            assert!(harness.install_url().starts_with("https://"));
            assert!(!harness.label().is_empty());
        }
        assert_eq!(AgentHarnessChoice::from_key("not-a-harness"), None);
    }

    /// Detection moved off the startup path, so "no CLI" and "not looked
    /// yet" became different states. A card that mixes them tells someone
    /// with the CLI installed to go and install it.
    #[test]
    fn a_harness_is_only_undetected_once_the_probe_has_reported() {
        let mut harness: [HarnessUiState; HARNESS_COUNT] =
            std::array::from_fn(|_| HarnessUiState::default());
        assert!(
            harness.iter().all(|state| !state.detected),
            "nothing is known before the probe thread reports"
        );

        // A harness that is not installed: reported, and still `None`.
        apply_harness_update(
            &mut harness,
            HarnessUpdate::Detected(AgentHarnessChoice::Kiro, Box::new(None)),
        );
        let kiro = &harness[AgentHarnessChoice::Kiro.index()];
        assert!(kiro.detected && kiro.info.is_none());

        // A harness that is installed.
        apply_harness_update(
            &mut harness,
            HarnessUpdate::Detected(
                AgentHarnessChoice::Codex,
                Box::new(Some(HarnessInfo {
                    id: kinewright_core::HarnessId::new("codex"),
                    executable: std::path::PathBuf::from("codex"),
                    version: Some("0.147.0".to_owned()),
                    authentication: AuthenticationStatus::Authenticated,
                    subscription_tier: None,
                })),
            ),
        );
        let codex = &harness[AgentHarnessChoice::Codex.index()];
        assert!(codex.detected);
        assert_eq!(
            codex.info.as_ref().unwrap().version.as_deref(),
            Some("0.147.0")
        );

        // A catalog lands separately and never un-reports the detection.
        assert!(!codex.models_loaded);
        apply_harness_update(
            &mut harness,
            HarnessUpdate::Catalog(
                AgentHarnessChoice::Codex,
                vec![kinewright_agent::ModelChoice {
                    id: "gpt-5.3-codex".to_owned(),
                    label: "GPT-5.3-Codex".to_owned(),
                    efforts: Vec::new(),
                    tiers: Vec::new(),
                }],
                Some("gpt-5.3-codex".to_owned()),
            ),
        );
        let codex = &harness[AgentHarnessChoice::Codex.index()];
        assert!(codex.detected && codex.models_loaded);
        assert_eq!(codex.models.len(), 1);
        assert_eq!(codex.default_model.as_deref(), Some("gpt-5.3-codex"));
        assert!(codex.info.is_some(), "the catalog must not clear detection");

        // A catalog for a harness the probe has not reached yet says
        // nothing about whether its CLI is there: catalogs are loaded for
        // all ten regardless, and several answer from a fallback list.
        apply_harness_update(
            &mut harness,
            HarnessUpdate::Catalog(AgentHarnessChoice::Muse, Vec::new(), None),
        );
        let muse = &harness[AgentHarnessChoice::Muse.index()];
        assert!(
            muse.models_loaded && !muse.detected,
            "a catalog must not settle detection"
        );

        // Every other harness is still unreported.
        assert_eq!(
            harness.iter().filter(|state| state.detected).count(),
            2,
            "only the harnesses the probe reported are settled"
        );
    }

    /// Re-review B D2: a branch-frame reply completing late binds only
    /// into the viewer it was asked for. It binds to its thread by identity
    /// when an earlier thread closed meanwhile (the old index pointed at the
    /// next thread), and is discarded after a project switch, its thread's
    /// removal, a newer review, a transport call or an edit of its branch.
    #[test]
    fn a_delayed_branch_frame_binds_only_into_its_own_viewer() {
        use kinewright_core::{
            AssetId, BlendMode, Clip, ClipContent, ClipId, SolidColor, Track, TrackId, TrackKind,
        };

        use crate::app::in1_tests::{in1_harness, in1_shutdown};
        let solid = Clip {
            id: ClipId(1),
            asset: AssetId(0),
            content: ClipContent::Solid(SolidColor {
                r: 20,
                g: 90,
                b: 160,
            }),
            timeline_start: TimeCode(0),
            source_range: TimeCode(0)..TimeCode(30),
            effects: vec![],
            transition_in: None,
            link: None,
            picture_only: false,
            enabled: true,
            enabled_curve: None,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode(0),
            audio_fade_out_frames: TimeCode(0),
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        };
        let document = Document {
            resolution: (64, 36),
            duration: TimeCode(30),
            tracks: vec![Track {
                id: TrackId(1),
                kind: TrackKind::Video,
                name: None,
                sync_lock: true,
                clips: vec![solid],
            }],
            ..Document::default()
        };
        let (mut app, _engine) = in1_harness(document);
        let ctx = egui::Context::default();
        app.add_agent_thread();
        app.add_agent_thread();
        let deadline = std::time::Duration::from_secs(20);
        // The reply of a review of focused thread `thread`, held.
        let review = |app: &mut KinewrightApp, thread: usize| {
            let project = app.focused_project;
            let branch = &app.projects[project].threads[thread].branch;
            let document = branch.compare().expect("the branch").document;
            app.review_agent_branch(&ctx, project, thread, document);
            app.ui_replies.1.recv_timeout(deadline).expect("a reply")
        };
        let reviewed = |app: &KinewrightApp, thread_id: u64| {
            let project = &app.projects[0];
            let thread = project.threads.iter().find(|t| t.id == thread_id);
            thread.map_or(0, |t| {
                t.provenance.json().matches("reviewed branch frame").count()
            })
        };
        let ids: Vec<u64> = app.projects[0].threads.iter().map(|t| t.id).collect();
        assert_eq!(ids.len(), 3);

        // Its thread by identity: thread 1 is at index 0 once 0 closes.
        let reply = review(&mut app, 1);
        app.close_agent_thread(0);
        reply(&mut app, &ctx);
        assert!(app.texture.is_some(), "bound");
        assert_eq!((reviewed(&app, ids[1]), reviewed(&app, ids[2])), (1, 0));

        // Its thread removed: nothing binds.
        app.texture = None;
        let reply = review(&mut app, 1);
        app.close_agent_thread(1);
        reply(&mut app, &ctx);
        assert!(app.texture.is_none(), "the thread closed");

        // A newer review supersedes it.
        let (older, newer) = (review(&mut app, 0), review(&mut app, 0));
        older(&mut app, &ctx);
        assert!(app.texture.is_none(), "superseded");
        newer(&mut app, &ctx);
        assert_eq!(reviewed(&app, ids[1]), 2, "the newer binds");

        // A transport call since: the viewer moved on.
        app.texture = None;
        let reply = review(&mut app, 0);
        app.seek_to(TimeCode(3));
        reply(&mut app, &ctx);
        assert!(app.texture.is_none(), "a transport call since");

        // Its branch edited since: the frame shows a document gone.
        let reply = review(&mut app, 0);
        let edit = kinewright_core::Operation::SetClipEnabled {
            clip: ClipId(1),
            enabled: false,
        };
        let core = app.projects[0].threads[0].branch.core();
        core.request(kinewright_core::Command::Do(edit))
            .expect("the edit");
        reply(&mut app, &ctx);
        assert!(app.texture.is_none(), "the branch moved on");

        // Another project focused: its viewer is not the requester's.
        let reply = review(&mut app, 0);
        app.new_project();
        assert_eq!(app.focused_project, 1);
        reply(&mut app, &ctx);
        assert!(app.texture.is_none(), "another project's viewer");
        assert_eq!(reviewed(&app, ids[1]), 2);
        in1_shutdown(&mut app);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn s3_an_owned_branch_frame_uses_its_own_certified_inputs() {
        use crate::app::in1_tests::{in1_harness_with_engine, in1_shutdown};
        use kinewright_media::{
            FfmpegMediaEngine, GpuContext,
            test_support::{TempDirectory, workspace_target_dir},
        };
        use kinewright_project::bundle::LoadedBundle;

        struct Retire(Option<crossbeam_channel::Receiver<()>>);
        impl Drop for Retire {
            fn drop(&mut self) {
                if let Some(done) = self.0.take() {
                    let result = done.recv_timeout(Duration::from_secs(30));
                    if !std::thread::panicking() {
                        assert_eq!(
                            result,
                            Err(crossbeam_channel::RecvTimeoutError::Disconnected)
                        );
                    }
                }
            }
        }

        let root = TempDirectory::new_in(&workspace_target_dir(), "c2-branch-thumbnail");
        let [fixture, replacement] =
            kinewright_project::c0_fixtures::build_c0_fixture_pair(root.root()).unwrap();
        let mut document = (*fixture.history.history().document).clone();
        document.media_pool[0].path = root.path("external.mkv");
        let document = Arc::new(document);
        let loaded = LoadedBundle::read(
            &fixture.path,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )
        .unwrap();
        let inputs_ref = loaded
            .manual_checkpoint()
            .unwrap()
            .input_manifest_ref
            .clone();
        let bundle = loaded.into_writer().unwrap();
        let inputs = bundle
            .store()
            .manual_playback_inputs(Arc::clone(&document), &inputs_ref)
            .unwrap();
        let blue = replacement
            .path
            .with_extension("kinewright-assets")
            .join("studio/objects")
            .join(&replacement.media.entry.object.sha256);
        std::fs::copy(blue, &document.media_pool[0].path).unwrap();
        let mut retired = Retire(None);
        let gpu = GpuContext::headless(true).unwrap();
        let media = Arc::new(
            FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu, root.path("engine")).unwrap(),
        );
        retired.0 = Some(media.teardown_observer());
        let (mut app, engine) = in1_harness_with_engine((*document).clone(), media);
        app.projects[0].studio.manual_inputs = Some(inputs);
        engine
            .unadmitted_media(Arc::new(Document::default()))
            .set_document(Arc::new(Document::default()));
        engine.test_applied_scene().unwrap();
        let context = egui::Context::default();
        let document = app.projects[0].threads[0]
            .branch
            .compare()
            .unwrap()
            .document;
        app.review_agent_branch(&context, 0, 0, document);
        let reply = app
            .ui_replies
            .1
            .recv_timeout(Duration::from_secs(30))
            .unwrap();
        reply(&mut app, &context);
        let texture = app.texture.as_ref().expect("C2_BRANCH_INPUT_HANDOFF").id();
        let output = context.run_ui(egui::RawInput::default(), |_| {});
        let (_, upload) = output
            .textures_delta
            .set
            .iter()
            .find(|(id, _)| *id == texture)
            .unwrap();
        let egui::ImageData::Color(image) = &upload.image;
        let pixel =
            image.pixels[(image.size[1] / 2) * image.size[0] + image.size[0] / 2].to_array();
        assert!(
            pixel[0] > 200 && pixel[1] < 30 && pixel[2] < 30 && pixel[3] == 255,
            "C2_BRANCH_CERTIFIED_PIXELS: {pixel:?}"
        );
        in1_shutdown(&mut app);
    }
}
