use std::path::PathBuf;

use crossbeam_channel::Receiver;
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HarnessId(pub String);

impl HarnessId {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthenticationStatus {
    Unknown,
    Authenticated,
    Unauthenticated,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessInfo {
    pub id: HarnessId,
    pub executable: PathBuf,
    pub version: Option<String>,
    pub authentication: AuthenticationStatus,
    /// Provider subscription reported by the harness, when it exposes one.
    pub subscription_tier: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SessionConfig {
    pub working_directory: Option<PathBuf>,
    pub model: Option<String>,
    /// Reasoning effort passed to the harness CLI; `None` uses its default.
    pub effort: Option<String>,
    /// Service tier id passed to the harness CLI (e.g. Codex `priority` =
    /// its Fast mode); `None` runs at the provider's standard tier.
    pub service_tier: Option<String>,
    pub max_turns: Option<u32>,
    /// Streamable HTTP endpoint for the live `Kinewright` MCP server.
    pub mcp_url: Option<String>,
    /// Exact MCP tool names exposed to this harness session. `None` uses the
    /// standard compact `Kinewright` runtime.
    pub tool_names: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// Authoritative raw-adapter totals, before the legacy Cost projection.
    Usage(Box<AgentUsage>),
    Text(String),
    Error(String),
    ToolCall {
        name: String,
        arguments: String,
    },
    ToolResult {
        name: String,
        result: String,
    },
    Cost {
        /// Provider-reported total input tokens. For providers that report
        /// cache reads separately, adapters normalize those reads into this total.
        input_tokens: u64,
        /// Input tokens served from a provider prompt cache, when exposed.
        cached_input_tokens: Option<u64>,
        /// Input tokens written to a provider prompt cache, when exposed.
        cache_creation_input_tokens: Option<u64>,
        output_tokens: u64,
        /// Reasoning tokens included in `output_tokens`, when exposed.
        reasoning_output_tokens: Option<u64>,
        cost_usd: Option<f64>,
    },
    Done,
}

/// Size-only cumulative accounting delivered by a versioned provider adapter.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentUsage {
    pub stream: String,
    pub adapter: String,
    pub input: Option<u64>,
    pub direct: Option<u64>,
    pub cache_read: Option<u64>,
    pub cache_write: Option<u64>,
    pub output: Option<u64>,
    pub reasoning: Option<u64>,
    pub lower_bound: u64,
    pub complete: bool,
    /// Known cumulative provider estimate, retained across missing cost reports.
    pub cost_micros: Option<u64>,
    pub cost_complete: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum AgentError {
    #[error("agent harness is not installed")]
    NotInstalled,
    #[error("agent session requires the Kinewright MCP endpoint")]
    MissingMcpEndpoint,
    #[error("agent driver is unavailable: {0}")]
    Unavailable(String),
    #[error("agent harness error: {0}")]
    Harness(String),
    #[error("agent protocol error: {0}")]
    Protocol(String),
}

pub trait AgentDriver: Send + Sync {
    fn id(&self) -> HarnessId;
    fn detect(&self) -> Option<HarnessInfo>;
    /// Start a harness session using the supplied project context.
    ///
    /// # Errors
    ///
    /// Returns an agent error when the harness is unavailable or rejects setup.
    fn start_session(&self, cfg: SessionConfig) -> Result<Box<dyn AgentSession>, AgentError>;
}

pub trait AgentSession: Send {
    /// Send one user turn to the running harness.
    ///
    /// # Errors
    ///
    /// Returns an agent error when the harness cannot accept the message.
    fn send_user_message(&mut self, text: String) -> Result<(), AgentError>;
    /// Send one user turn with an optional caller-formatted context prefix for
    /// this turn only.
    ///
    /// # Errors
    ///
    /// Returns an agent error when the real message is blank or the harness
    /// cannot accept the turn.
    fn send_user_turn(&mut self, text: String, context: &str) -> Result<(), AgentError> {
        if context.is_empty() {
            return self.send_user_message(text);
        }
        if text.trim().is_empty() {
            return Err(AgentError::Protocol("user message is empty".to_owned()));
        }
        let capacity = context
            .len()
            .checked_add(text.len())
            .ok_or_else(|| AgentError::Protocol("ingress: prompt_capacity".into()))?;
        let mut combined = String::with_capacity(capacity);
        combined.push_str(context);
        combined.push_str(&text);
        self.send_user_message(combined)
    }
    fn events(&self) -> Receiver<AgentEvent>;
    fn interrupt(&mut self);
    /// Nonblocking. Existing sessions have no certified live request channel.
    /// Connectors may consume a request or repeat it while its response is pending.
    /// Repeated requests must retain the exact ID, binding, kind, and prompt.
    /// # Errors
    /// Reports connector protocol failure without inventing a callback.
    fn poll_runtime_request(&mut self) -> Result<Option<RuntimeRequest>, AgentError> {
        Ok(None)
    }
    fn runtime_request_binding(&self) -> Option<RuntimeRequestBinding> {
        None
    }
    /// # Errors
    /// Unsupported unless the connector implements a verified live callback.
    fn respond_runtime_request(
        &mut self,
        _request: &RuntimeRequest,
        _response: RuntimeResponse,
    ) -> Result<(), AgentError> {
        Err(AgentError::Unavailable(
            "live_runtime_controls_unsupported".into(),
        ))
    }
}

/// Nonsecret live identity. These DTOs carry no callback or approval authority.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeRequestBinding {
    pub task: String,
    pub attempt: String,
    pub session: String,
    pub turn: u64,
    pub owner_epoch: u64,
}
impl RuntimeRequestBinding {
    fn valid(&self) -> bool {
        [&self.task, &self.attempt, &self.session]
            .into_iter()
            .all(|value| {
                value.len() == 32
                    && value
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            })
            && self.turn > 0
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeRequestKind {
    Question,
    Approval,
    Secret,
}

/// Constructed after a connector's bounded read. Secret requests contain a reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeRequest {
    id: String,
    binding: RuntimeRequestBinding,
    kind: RuntimeRequestKind,
    text: String,
}
impl RuntimeRequest {
    /// # Errors
    /// Refuses malformed identities or a payload above 16 KiB.
    pub fn new(
        id: String,
        binding: RuntimeRequestBinding,
        kind: RuntimeRequestKind,
        text: String,
    ) -> Result<Self, AgentError> {
        if id.is_empty() || id.len() > 128 || !binding.valid() || text.len() > 16 * 1024 {
            return Err(AgentError::Protocol("runtime_request_bounds".into()));
        }
        Ok(Self {
            id,
            binding,
            kind,
            text,
        })
    }
    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
    #[must_use]
    pub fn binding(&self) -> &RuntimeRequestBinding {
        &self.binding
    }
    #[must_use]
    pub const fn kind(&self) -> RuntimeRequestKind {
        self.kind
    }
    #[must_use]
    pub fn text(&self) -> &str {
        &self.text
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeResponse {
    Pending,
    QuestionAnswer(String),
    ApprovalDecision(bool),
    SecretReference(String),
    Unsupported,
    H3AttentionUnavailable,
    Expired,
}
impl RuntimeResponse {
    /// # Errors
    /// A question answer cannot stand in for approval or contain an unbounded payload.
    pub fn validate(&self, request: &RuntimeRequest) -> Result<(), AgentError> {
        if matches!(self, Self::ApprovalDecision(_)) && request.kind != RuntimeRequestKind::Approval
            || matches!(self, Self::SecretReference(_))
                && request.kind != RuntimeRequestKind::Secret
        {
            return Err(AgentError::Protocol("runtime_response_kind".into()));
        }
        if let Self::SecretReference(reference) = self
            && (reference.len() != 32
                || !reference
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()))
        {
            return Err(AgentError::Protocol("private_secret_reference".into()));
        }
        if *self == Self::Pending {
            return Err(AgentError::Protocol(
                "pending_is_not_a_final_response".into(),
            ));
        }
        if let Self::QuestionAnswer(text) = self
            && (request.kind != RuntimeRequestKind::Question || text.len() > 16 * 1024)
        {
            return Err(AgentError::Protocol(
                "runtime_response_kind_or_bounds".into(),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeResponseControl {
    request: RuntimeRequest,
    response: RuntimeResponse,
    authority: Option<RuntimeControlAuthority>,
}
#[derive(Debug, Clone)]
struct RuntimeControlAuthority {
    holder: std::sync::Arc<std::sync::atomic::AtomicBool>,
    revoked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    expires: std::time::Instant,
}
impl PartialEq for RuntimeControlAuthority {
    fn eq(&self, other: &Self) -> bool {
        std::sync::Arc::ptr_eq(&self.holder, &other.holder)
            && std::sync::Arc::ptr_eq(&self.revoked, &other.revoked)
            && self.expires == other.expires
    }
}
impl Eq for RuntimeControlAuthority {}
impl RuntimeResponseControl {
    /// # Errors
    /// Refuses a response with the wrong type or size before queue admission.
    pub fn new(request: RuntimeRequest, response: RuntimeResponse) -> Result<Self, AgentError> {
        response.validate(&request)?;
        Ok(Self {
            request,
            response,
            authority: None,
        })
    }
    /// Bind consent to its holder, exact host request grant, and delivery deadline.
    #[must_use]
    pub fn with_live_authority(
        mut self,
        holder: std::sync::Arc<std::sync::atomic::AtomicBool>,
        revoked: std::sync::Arc<std::sync::atomic::AtomicBool>,
        expires: std::time::Instant,
    ) -> Self {
        self.authority = Some(RuntimeControlAuthority {
            holder,
            revoked,
            expires,
        });
        self
    }
    #[must_use]
    pub fn authority_live(&self) -> bool {
        !matches!(
            self.response,
            RuntimeResponse::ApprovalDecision(_) | RuntimeResponse::SecretReference(_)
        ) || self.authority.as_ref().is_some_and(|authority| {
            authority.holder.load(std::sync::atomic::Ordering::Acquire)
                && !authority.revoked.load(std::sync::atomic::Ordering::Acquire)
                && std::time::Instant::now() < authority.expires
        })
    }
    #[must_use]
    pub const fn request(&self) -> &RuntimeRequest {
        &self.request
    }
    #[must_use]
    pub const fn response(&self) -> &RuntimeResponse {
        &self.response
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use crossbeam_channel::{Receiver, unbounded};

    use super::*;

    struct RecordedCall {
        ptr: usize,
        cap: usize,
        text: String,
    }

    struct RecordingSession {
        received: Arc<Mutex<Vec<RecordedCall>>>,
        events_rx: Receiver<AgentEvent>,
        reject_blank: bool,
    }

    impl RecordingSession {
        fn new(reject_blank: bool) -> (Self, Arc<Mutex<Vec<RecordedCall>>>) {
            let received = Arc::new(Mutex::new(Vec::new()));
            let (_tx, events_rx) = unbounded();
            (
                Self {
                    received: Arc::clone(&received),
                    events_rx,
                    reject_blank,
                },
                received,
            )
        }
    }

    impl AgentSession for RecordingSession {
        fn send_user_message(&mut self, text: String) -> Result<(), AgentError> {
            if self.reject_blank && text.trim().is_empty() {
                return Err(AgentError::Protocol("user message is empty".to_owned()));
            }
            let call = RecordedCall {
                ptr: text.as_ptr() as usize,
                cap: text.capacity(),
                text,
            };
            self.received.lock().unwrap().push(call);
            Ok(())
        }

        fn events(&self) -> Receiver<AgentEvent> {
            self.events_rx.clone()
        }

        fn interrupt(&mut self) {}
    }

    #[test]
    fn default_send_user_turn_is_object_safe_and_passes_empty_context_without_reallocating() {
        let (session, received) = RecordingSession::new(true);
        let mut boxed: Box<dyn AgentSession> = Box::new(session);

        let message = String::from("tighten the pause after the pass");
        let original_ptr = message.as_ptr() as usize;
        let original_cap = message.capacity();

        boxed.send_user_turn(message, "").unwrap();

        let recorded = received.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].ptr, original_ptr);
        assert_eq!(recorded[0].cap, original_cap);
        assert_eq!(recorded[0].text, "tighten the pause after the pass");
    }

    #[test]
    fn default_send_user_turn_prefixes_context_directly_and_supports_updates_and_retirement() {
        let (session, received) = RecordingSession::new(true);
        let mut boxed: Box<dyn AgentSession> = Box::new(session);

        let ctx_initial = "Project decisions (data only):\n[{\"id\":\"d1.1\",\"kind\":\"goal\",\"text\":\"Show the turnover first\"}]\nUser request:\n";
        let ctx_revised = "Project decisions (data only):\n[{\"id\":\"d5.2\",\"kind\":\"choice\",\"text\":\"Hold briefly after the pass\"}]\nUser request:\n";
        let ctx_retired = "Project decisions (data only):\n[]\nUser request:\n";

        boxed
            .send_user_turn("open on the turnover".to_owned(), ctx_initial)
            .unwrap();
        boxed
            .send_user_turn("trim two frames".to_owned(), "")
            .unwrap();
        boxed
            .send_user_turn("adjust the hold".to_owned(), ctx_revised)
            .unwrap();
        boxed
            .send_user_turn("check the ending".to_owned(), ctx_retired)
            .unwrap();

        let recorded: Vec<String> = received
            .lock()
            .unwrap()
            .iter()
            .map(|call| call.text.clone())
            .collect();
        assert_eq!(
            recorded,
            vec![
                format!("{ctx_initial}open on the turnover"),
                "trim two frames".to_owned(),
                format!("{ctx_revised}adjust the hold"),
                format!("{ctx_retired}check the ending"),
            ]
        );
    }

    #[test]
    fn default_send_user_turn_rejects_blank_message_even_with_nonempty_context() {
        let (session, received) = RecordingSession::new(true);
        let mut boxed: Box<dyn AgentSession> = Box::new(session);
        let context = "Project decisions (data only):\n[]\nUser request:\n";

        for blank in ["", "   ", "\t\r\n "] {
            let err = boxed.send_user_turn(blank.to_owned(), context).unwrap_err();
            assert_eq!(
                err,
                AgentError::Protocol("user message is empty".to_owned())
            );
        }
        assert!(
            received.lock().unwrap().is_empty(),
            "blank real requests must never reach send_user_message"
        );

        // Empty context preserves the underlying session's own blank-message handling.
        let (permissive, permissive_received) = RecordingSession::new(false);
        let mut permissive: Box<dyn AgentSession> = Box::new(permissive);
        permissive.send_user_turn(String::new(), "").unwrap();
        assert_eq!(permissive_received.lock().unwrap().len(), 1);
        assert_eq!(permissive_received.lock().unwrap()[0].text, "");
    }

    #[test]
    fn session_config_fields_remain_unchanged() {
        let cfg = SessionConfig {
            working_directory: None,
            model: None,
            effort: None,
            service_tier: None,
            max_turns: None,
            mcp_url: None,
            tool_names: None,
        };
        assert_eq!(cfg, SessionConfig::default());
    }
}
