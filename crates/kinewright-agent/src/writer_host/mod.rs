//! Product-owned, serialized named-project IO and authenticated UI-free sessions.
#![allow(clippy::missing_errors_doc, clippy::too_many_lines)]
const HOST_REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);
// Leave transport time for the authenticated pre-dispatch expiry response.
#[cfg(target_os = "linux")]
const HOST_STARTUP_WAIT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(55);
mod attention;
mod dialogue_measurements;
#[cfg(test)]
mod hooks_tests;
mod issuer;
pub use issuer::HostIssuer;
mod auth;
pub(crate) mod codex_instructions;
mod context_publication;
mod continuation;
mod manual;
#[cfg(target_os = "linux")]
pub(crate) mod native_invocation;
#[cfg(target_os = "linux")]
mod notify;
mod orchestration;
mod owned_media;
mod protocol;
#[cfg(target_os = "linux")]
pub(crate) mod provider_readiness;
pub mod receipt_reconciliation;
mod recovery;
mod resolve;
pub mod review_expectations;
#[cfg(all(test, target_os = "linux"))]
pub(crate) mod review_live_grant;
#[cfg(target_os = "linux")]
pub mod review_overlays;
pub mod review_stills;
mod revise;
pub(crate) mod run_inputs;
pub(crate) mod spending;
#[cfg(target_os = "linux")]
pub(crate) mod studio_runtime;
#[cfg(all(target_os = "linux", feature = "test-util"))]
pub use studio_runtime::RecoveryPhase;
#[cfg(all(target_os = "linux", feature = "test-util"))]
pub use studio_runtime::fixture::{ProtocolFixture, ProtocolFixtureMode, ProtocolObservation};
#[cfg(all(target_os = "linux", feature = "test-util"))]
mod completion_fixture;
#[cfg(all(target_os = "linux", feature = "test-util"))]
pub use completion_fixture::CompletionFixture;
mod editorial;
mod provider_usage;
#[cfg(target_os = "linux")]
mod review_job;
mod settled_release;
mod task_completion;
pub(crate) mod task_context;
mod task_history;
pub(crate) mod task_preparation;
pub use task_completion::{CompletionPhase, CompletionState, CompletionStatus};
pub(crate) mod task_mcp;
pub use crate::orchestration::director_setting::{
    DirectorSetting, DirectorStatus, configured_director, director_choices, director_status,
    scheduler_settings_directory, write_director_setting,
};
pub use crate::orchestration::specialist_setting::{
    SpecialistChoice, SpecialistStatus, configured_specialist, specialist_choices,
    specialist_status, write_specialist_setting,
};
mod snapshot_lease;
#[cfg(all(test, target_os = "linux"))]
mod snapshot_lease_tests;
mod switch;
mod voice;
pub use snapshot_lease::{SnapshotLeaseError, SnapshotLeaseRemote};
#[cfg(all(test, target_os = "linux"))]
mod voice_tests;
pub use attention::{
    AttentionAnswer, AttentionOutcome, AttentionPrompt, HostRunObserver, LiveAttentionResponse,
};
pub use auth::HostAuth;
use auth::PinnedPath;
use axum::{
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
pub use continuation::{DetachOutcome, HostOwnedInputClosure};
use kinewright_core::{AgentDriver, AgentEvent, AttachmentState, Document, SessionConfig};
use kinewright_project::operation_actor::Core;
use kinewright_project::{
    bundle::{BundleError, BundleSaveReport},
    bundle_copy::{BundleCopy, CopyStatus},
    bundle_records::{BranchId, ObjectRef},
    bundle_rescue::{RescueConsent, RescueOutcome, RescueSelection},
    editing_session::Ja1EditingSession,
    source_boundary::{
        BorrowedSnapshotBinding, BorrowedSourceDescriptor, BorrowedSourceReader,
        SOURCE_READ_CHUNK_BYTES,
    },
    storage_budget::StorageLimits,
};
pub use orchestration::{
    DurableRunAccounting, DurableTaskAccounting, MetadataIssuer, RunViewPage,
    ScopedOrchestrationRequest,
};
pub use protocol::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, VecDeque},
    fmt::Write as _,
    io::{BufRead, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
pub use voice::{VoiceReceipt, VoiceStatus};

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Refused(#[from] HostRefusal),
    #[error("host protocol: {0}")]
    Protocol(String),
}
impl From<BundleError> for HostError {
    fn from(value: BundleError) -> Self {
        HostRefusal::from(value).into()
    }
}
impl HostError {
    fn refusal(&self) -> HostRefusal {
        match self {
            Self::Refused(r) => r.clone(),
            Self::Io(e) => HostRefusal {
                code: "io".into(),
                message: e.to_string(),
                native_code: e.raw_os_error(),
            },
            Self::Json(_) => HostRefusal::new("invalid_request", "invalid bounded protocol value"),
            Self::Protocol(s) => HostRefusal::new("host_protocol", s),
        }
    }
}

#[derive(Clone)]
pub struct HostClient {
    bootstrap: HostBootstrap,
    editor: Option<String>,
}
impl std::fmt::Debug for HostClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostClient")
            .field("endpoint", &self.bootstrap.endpoint)
            .finish_non_exhaustive()
    }
}
impl HostClient {
    #[allow(
        clippy::needless_pass_by_value,
        reason = "Client construction owns all attachment inputs and retains canonical owned roots"
    )]
    pub fn connect(
        endpoint: HostEndpoint,
        auth: HostAuth,
        roots: SessionRoots,
    ) -> Result<Self, HostError> {
        if !endpoint.address.ip().is_loopback()
            || endpoint.protocol != HOST_PROTOCOL
            || endpoint.project.is_empty()
            || endpoint.project.len() > 256
        {
            return Err(HostRefusal::new(
                "attachment_refused",
                "loopback, exact protocol and project identity required",
            )
            .into());
        }
        Ok(Self {
            editor: None,
            bootstrap: HostBootstrap {
                endpoint,
                auth,
                roots: roots.canonicalize()?,
            },
        })
    }
    #[must_use]
    pub fn with_roots(&self, roots: SessionRoots) -> Self {
        Self {
            editor: self.editor.clone(),
            bootstrap: HostBootstrap {
                roots,
                ..self.bootstrap.clone()
            },
        }
    }
    #[must_use]
    pub fn endpoint(&self) -> &HostEndpoint {
        &self.bootstrap.endpoint
    }
    /// A recovery retry belongs to the same authenticated attachment, not just its URL.
    #[must_use]
    pub fn same_attachment(&self, other: &Self) -> bool {
        self.endpoint().address == other.endpoint().address
            && self.endpoint().project == other.endpoint().project
            && self.endpoint().protocol == other.endpoint().protocol
            && self
                .bootstrap
                .auth
                .accepts(Some(&other.bootstrap.auth.bearer()))
            && self.editor == other.editor
    }
    #[must_use]
    pub fn bootstrap(&self) -> HostBootstrap {
        self.bootstrap.clone()
    }
    #[must_use]
    pub fn with_manual_editor(&self, private_client: String) -> Self {
        Self {
            bootstrap: self.bootstrap.clone(),
            editor: Some(private_client),
        }
    }
    pub fn request(&self, command: HostCommand) -> Result<HostReply, HostError> {
        self.request_operation(command, None)
    }
    /// One GUI foreground operation may retry its exact in-memory result.
    pub fn request_operation(
        &self,
        command: HostCommand,
        operation: Option<u64>,
    ) -> Result<HostReply, HostError> {
        if let Err(refusal) = command.check_snapshot_capacity() {
            self.note_barrier_capacity_refusal(&command, operation);
            return Err(refusal.into());
        }
        let request = HostRequest {
            editor: self.editor.clone(),
            operation,
            protocol: self.endpoint().protocol,
            project: self.endpoint().project.clone(),
            roots: self.bootstrap.roots.clone(),
            command,
        };
        let body = serde_json::to_vec(&request)?;
        if let Err(refusal) = request
            .command
            .check_request_capacity(body.len(), request.command.ingress_bytes())
        {
            if refusal.code == "snapshot_capacity" {
                self.note_barrier_capacity_refusal(&request.command, operation);
            }
            return Err(refusal.into());
        }
        drop(request);
        let response = self.post_owned("host", body)?;
        let reply: HostReply = serde_json::from_slice(&response)?;
        if operation.is_some()
            && let Some(error) = &reply.error
            && matches!(error.code.as_str(), "operation_changed" | "manual_client")
        {
            return Err(error.clone().into());
        }
        Ok(reply)
    }
    fn note_barrier_capacity_refusal(&self, command: &HostCommand, operation: Option<u64>) {
        let (door, barrier) = match command {
            HostCommand::PublishBarrier { barrier } => {
                (BarrierCapacityDoor::PublishBarrier, barrier.as_ref())
            }
            HostCommand::ConfirmBarrier { barrier, .. } => {
                (BarrierCapacityDoor::ConfirmBarrier, barrier.as_ref())
            }
            _ => return,
        };
        let notice = BarrierCapacityRef {
            door,
            client: &barrier.client,
            switch_generation: barrier.switch_generation,
            checkpoint_ref: &barrier.checkpoint_ref,
            before_sha256: &barrier.before.history_sha256,
            after_sha256: &barrier.after.history_sha256,
            has_editor: self.editor.as_deref() == Some(barrier.client.as_str()),
            operation,
        };
        if let Ok(body) = serde_json::to_vec(&notice) {
            let _ = self.post("recovery-capacity", &body);
        }
    }
    /// Admit one destination chosen explicitly by the person. Connector/MCP ingress refuses
    /// this command; returned roots only enable this exact retained destination capability.
    pub fn admit_destination(&self, destination: &Path) -> Result<Self, HostError> {
        let reply = self.request(HostCommand::AdmitDestination {
            destination: destination.into(),
        })?;
        if let Some(error) = reply.error {
            return Err(error.into());
        }
        Ok(self.with_roots(reply.status.admitted_roots))
    }
    fn post(&self, route: &str, body: &[u8]) -> Result<Vec<u8>, HostError> {
        self.post_owned(route, body.to_vec())
    }
    fn post_owned(&self, route: &str, body: Vec<u8>) -> Result<Vec<u8>, HostError> {
        let roots = self.bootstrap.roots.wire_header()?;
        let response = reqwest::blocking::Client::builder()
            .timeout(HOST_REQUEST_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| HostError::Protocol("could not construct loopback transport".into()))?
            .post(format!("http://{}/{route}", self.endpoint().address))
            .header("authorization", self.bootstrap.auth.bearer())
            .header("x-kinewright-project", &self.endpoint().project)
            .header("x-kinewright-protocol", HOST_PROTOCOL.to_string())
            .header("x-kinewright-roots", roots)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .map_err(|_| {
                HostError::Protocol(
                    "host connection failed; retained ownership must be re-established".into(),
                )
            })?;
        let status = response.status();
        if !status.is_success()
            && !matches!(
                status,
                reqwest::StatusCode::SERVICE_UNAVAILABLE | reqwest::StatusCode::TOO_MANY_REQUESTS
            )
        {
            return Err(HostRefusal::new(
                "attachment_refused",
                "authentication, project, protocol, roots or ingress admission refused",
            )
            .into());
        }
        let mut bytes = Vec::new();
        response
            .take((HOST_BODY_BYTES + 1) as u64)
            .read_to_end(&mut bytes)?;
        if bytes.len() > HOST_BODY_BYTES {
            return Err(
                HostRefusal::new("capacity", "host reply exceeds protocol capacity").into(),
            );
        }
        if matches!(
            status,
            reqwest::StatusCode::SERVICE_UNAVAILABLE | reqwest::StatusCode::TOO_MANY_REQUESTS
        ) {
            let refusal: HostRefusal = serde_json::from_slice(&bytes)?;
            return Err(refusal.into());
        }
        Ok(bytes)
    }
    /// Bootstrap is sent through a pipe; the child prints only public discovery.
    pub fn launch(executable: &Path, config: HostConfig) -> Result<(Self, Child), HostError> {
        Self::launch_with_issuer(executable, config).map(|(client, child, _issuer)| (client, child))
    }
    pub fn launch_with_issuer(
        executable: &Path,
        config: HostConfig,
    ) -> Result<(Self, Child, HostIssuer), HostError> {
        let auth = HostAuth::generate()?;
        let issuer = HostAuth::generate()?;
        let bootstrap = serde_json::to_vec(&HostLaunch {
            config: config.clone(),
            auth: auth.clone(),
            issuer: Some(issuer.clone()),
        })?;
        let mut child = Command::new(executable)
            .arg("host")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let pipes = child.stdin.take().zip(child.stdout.take());
        let Some((mut stdin, stdout)) = pipes else {
            let _ = child.kill();
            let _ = child.wait();
            return Err(HostError::Protocol("missing bootstrap pipes".into()));
        };
        let (ready, result) = crossbeam_channel::bounded(1);
        let reader = match thread::Builder::new()
            .name("kinewright-host-bootstrap".into())
            .spawn(move || {
                let read = || -> Result<HostEndpoint, HostError> {
                    stdin.write_all(&bootstrap)?;
                    stdin.write_all(b"\n")?;
                    drop(stdin);
                    let mut line = String::new();
                    std::io::BufReader::new(stdout)
                        .take(16_385)
                        .read_line(&mut line)?;
                    if line.len() > 16_384 {
                        return Err(HostError::Protocol("oversized discovery".into()));
                    }
                    Ok(serde_json::from_str(&line)?)
                };
                let _ = ready.send(read());
            }) {
            Ok(reader) => reader,
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error.into());
            }
        };
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        let endpoint = loop {
            match result.try_recv() {
                Ok(result) => break result,
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    break Err(HostError::Protocol("host bootstrap stopped".into()));
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {}
            }
            if std::time::Instant::now() >= deadline {
                break Err(HostError::Protocol(
                    "host startup exceeded five seconds".into(),
                ));
            }
            thread::park_timeout(Duration::from_millis(5));
        };
        let client = endpoint.and_then(|endpoint| {
            if endpoint.project != config.project {
                return Err(HostRefusal::new(
                    "project_refused",
                    "host discovery differs from requested project",
                )
                .into());
            }
            Self::connect(endpoint, auth, config.roots)
        });
        if client.is_err() {
            let _ = child.kill();
            let _ = child.wait();
        }
        // Killing and reaping closes both pipes, so even a timed-out writer/reader retires.
        let _ = reader.join();
        client.and_then(|client| {
            let issuer = HostIssuer::new(
                client.endpoint().clone(),
                issuer,
                client.bootstrap.roots.clone(),
            )?;
            Ok((client, child, issuer))
        })
    }
    /// One JSON-RPC line in, one response line out. Notifications have no stdout reply.
    pub fn proxy_stdio(
        &self,
        input: impl BufRead,
        mut output: impl Write,
    ) -> Result<(), HostError> {
        let mut input = input;
        loop {
            let mut bytes = Vec::new();
            let read = (&mut input)
                .take((HOST_BODY_BYTES + 1) as u64)
                .read_until(b'\n', &mut bytes)?;
            if read == 0 {
                break;
            }
            if bytes.len() > HOST_BODY_BYTES {
                return Err(HostRefusal::new(
                    "capacity",
                    "stdio message exceeds protocol capacity",
                )
                .into());
            }
            let value: serde_json::Value = serde_json::from_slice(&bytes)?;
            let response = self.post("mcp", &bytes)?;
            if value.get("id").is_some() {
                output.write_all(&response)?;
                output.write_all(b"\n")?;
                output.flush()?;
            }
        }
        Ok(())
    }
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostLaunch {
    pub config: HostConfig,
    pub auth: HostAuth,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<HostAuth>,
}

struct ServerThread {
    stop: Arc<tokio::sync::Notify>,
    thread: Option<JoinHandle<()>>,
}
impl Drop for ServerThread {
    fn drop(&mut self) {
        self.stop.notify_one();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
pub struct WriterHost {
    lifecycle: Arc<HostLifecycle>,
    #[cfg(target_os = "linux")]
    runtime: Arc<studio_runtime::StudioRuntime>,
    endpoint: HostEndpoint,
    auth: HostAuth,
    roots: SessionRoots,
    server: ServerThread,
    owner: std::sync::Weak<Mutex<HostCommandOwner>>,
}
impl WriterHost {
    pub fn start(config: HostConfig) -> Result<Self, HostError> {
        Self::start_with_auth(config, HostAuth::generate()?)
    }
    pub fn start_with_auth(config: HostConfig, auth: HostAuth) -> Result<Self, HostError> {
        Self::start_with_issuer(config, auth, None)
    }
    pub fn start_with_issuer(
        config: HostConfig,
        auth: HostAuth,
        issuer: Option<HostAuth>,
    ) -> Result<Self, HostError> {
        Self::start_inner(
            config,
            auth,
            issuer,
            #[cfg(target_os = "linux")]
            studio_runtime::RuntimePorts::default(),
        )
    }
    fn start_inner(
        config: HostConfig,
        auth: HostAuth,
        issuer: Option<HostAuth>,
        #[cfg(target_os = "linux")] ports: studio_runtime::RuntimePorts,
    ) -> Result<Self, HostError> {
        Self::start_in_pool(
            config,
            auth,
            issuer,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
            #[cfg(target_os = "linux")]
            ports,
        )
    }
    fn start_in_pool(
        config: HostConfig,
        auth: HostAuth,
        issuer: Option<HostAuth>,
        pool: &kinewright_project::operation_history::HistoryPool,
        #[cfg(target_os = "linux")] ports: studio_runtime::RuntimePorts,
    ) -> Result<Self, HostError> {
        let mut owner = HostCommandOwner::open_in_pool(config.clone(), pool)?;
        owner.register_attachment(
            auth.clone(),
            "private-bootstrap".into(),
            AttachmentRole::Editor,
            config.roots.clone(),
            true,
        )?;
        let owner = Arc::new(Mutex::new(owner));
        let lifecycle = {
            let mut state = owner
                .lock()
                .map_err(|_| HostError::Protocol("host owner unavailable".into()))?;
            state.runtime_owner = Arc::downgrade(&owner);
            Arc::clone(&state.lifecycle)
        };
        #[cfg(target_os = "linux")]
        let runtime = studio_runtime::StudioRuntime::new(&owner, ports);
        let roots = config.roots.canonicalize()?;
        let (listener, address) = bind_loopback()?;
        let endpoint = HostEndpoint {
            address,
            project: config.project,
            protocol: HOST_PROTOCOL,
        };
        let stop = Arc::new(tokio::sync::Notify::new());
        let state = Arc::new(HttpState {
            lifecycle: Arc::clone(&lifecycle),
            #[cfg(target_os = "linux")]
            runtime: runtime.clone(),
            issuer,
            stop: Arc::clone(&stop),
            bootstrap: HostBootstrap {
                endpoint: endpoint.clone(),
                auth: auth.clone(),
                roots: roots.clone(),
            },
            owner: Arc::clone(&owner),
            ingress: Arc::new(tokio::sync::Semaphore::new(1)),
            lease_ingress: Arc::new(tokio::sync::Semaphore::new(64)),
        });
        let router = axum::Router::new()
            .route("/issuer", post(issuer::issuer_request))
            .route("/host", post(host_request))
            .route("/recovery-capacity", post(recovery_capacity_request))
            .route("/voice", post(voice::upload_request))
            .route("/snapshot-lease", post(snapshot_lease::lease_request))
            .route("/mcp", post(mcp_request))
            .with_state(state);
        let server = serve(listener, router, "kinewright-writer-host", stop)?;
        // A reopened Checking or ReadyToSeal job continues to its seal.
        #[cfg(target_os = "linux")]
        review_job::resume_after_open(&owner);
        Ok(Self {
            lifecycle,
            endpoint,
            auth,
            roots,
            server,
            owner: Arc::downgrade(&owner),
            #[cfg(target_os = "linux")]
            runtime,
        })
    }
    #[cfg(all(target_os = "linux", feature = "test-util"))]
    pub fn start_protocol_fixture(
        config: HostConfig,
        fixture: &ProtocolFixture,
    ) -> Result<Self, HostError> {
        Self::start_inner(config, HostAuth::generate()?, None, fixture.ports())
    }
    #[cfg(all(target_os = "linux", feature = "test-util"))]
    pub fn start_protocol_fixture_with_issuer(
        config: HostConfig,
        fixture: &ProtocolFixture,
    ) -> Result<(Self, HostIssuer), HostError> {
        let issuer = HostAuth::generate()?;
        let host = Self::start_inner(
            config,
            HostAuth::generate()?,
            Some(issuer.clone()),
            fixture.ports(),
        )?;
        let capability = HostIssuer::new(host.endpoint.clone(), issuer, host.roots.clone())?;
        Ok((host, capability))
    }
    /// Inject one root operation failure per upcoming manual commit.
    ///
    /// # Panics
    /// If the fixture has stopped, a fault is already armed, or attempts is zero.
    #[cfg(all(target_os = "linux", feature = "test-util"))]
    pub fn fail_manual_root_for_test(&self, point: &'static str, attempts: usize) {
        assert!(attempts > 0);
        let owner = self.owner.upgrade().expect("live fixture owner");
        let mut owner = owner.lock().expect("fixture owner");
        assert!(owner.manual_root_fault.is_none());
        owner.manual_root_fault = Some((point, attempts));
    }
    /// Trusted local issuance. This method is never exposed as an HTTP or MCP command.
    pub fn attach(
        &self,
        subject: String,
        role: AttachmentRole,
        roots: SessionRoots,
    ) -> Result<HostClient, HostError> {
        let owner = self
            .owner
            .upgrade()
            .ok_or_else(|| HostRefusal::new("attachment_refused", "host stopped"))?;
        let auth = owner
            .lock()
            .map_err(|_| HostRefusal::new("retention_lost", RETENTION_LOST))?
            .issue_attachment(subject, role, roots.clone())?;
        HostClient::connect(self.endpoint.clone(), auth, roots)
    }
    /// Trusted local issuer action; never an HTTP or MCP command.
    pub fn discard_detached_handoff(&self, expected_client: &str) -> Result<(), HostError> {
        let owner = self
            .owner
            .upgrade()
            .ok_or_else(|| HostRefusal::new("attachment_refused", "host stopped"))?;
        let mut owner = owner
            .lock()
            .map_err(|_| HostRefusal::new("retention_lost", RETENTION_LOST))?;
        owner.discard_detached_handoff(expected_client)
    }
    #[must_use]
    pub fn client(&self) -> HostClient {
        HostClient {
            editor: None,
            bootstrap: HostBootstrap {
                endpoint: self.endpoint.clone(),
                auth: self.auth.clone(),
                roots: self.roots.clone(),
            },
        }
    }
    #[must_use]
    pub fn endpoint(&self) -> &HostEndpoint {
        &self.endpoint
    }
    #[cfg(feature = "test-util")]
    #[must_use]
    pub fn shutdown_requested(&self) -> bool {
        self.lifecycle.stopping()
    }

    pub fn shutdown(self) -> Result<(), HostError> {
        drop(self);
        Ok(())
    }
    /// Waits for an authenticated Shutdown command; dropping the router runs all owner Drops.
    ///
    /// JA-1 S6 C3: after an explicit detach, the owner fences itself once no
    /// retained work remains; this loop then finishes the exit exactly as an
    /// authenticated `Shutdown` does.
    pub fn wait(self) {
        self.wait_until_stopped();
    }
    /// `wait`'s loop; tests run it on a scoped thread beside the fixture.
    pub(crate) fn wait_until_stopped(&self) {
        // The shipping child calls wait only after flushing discovery.
        #[cfg(target_os = "linux")]
        self.runtime.update();
        if let Some(thread) = &self.server.thread {
            let mut exiting = false;
            let mut polls = 0_u32;
            while !thread.is_finished() {
                polls = polls.wrapping_add(1);
                if !exiting
                    && polls.is_multiple_of(DETACHED_POLL_TICKS)
                    && let Some(owner) = self.owner.upgrade()
                {
                    HostCommandOwner::poll_detached(&owner);
                }
                if !exiting && self.lifecycle.detached_exit_requested() {
                    exiting = true;
                    if let Some(owner) = self.owner.upgrade() {
                        finish_shutdown(
                            &owner,
                            #[cfg(target_os = "linux")]
                            &self.runtime,
                            &self.server.stop,
                        );
                    } else {
                        self.server.stop.notify_one();
                    }
                }
                thread::park_timeout(Duration::from_millis(20));
            }
        }
    }
}
/// `wait` parks 20 ms per tick; a detached host polls its work every 100 ms.
const DETACHED_POLL_TICKS: u32 = 5;
impl Drop for WriterHost {
    fn drop(&mut self) {
        if let Some(owner) = self.owner.upgrade() {
            let mut owner = owner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            owner.fence_shutdown();
            drop(owner);
            #[cfg(target_os = "linux")]
            if let Some(owner) = self.owner.upgrade() {
                HostCommandOwner::join_review_for_shutdown(&owner);
            }
        }
        #[cfg(target_os = "linux")]
        self.runtime.stop();
        self.lifecycle.join_media_workers();
        self.server.stop.notify_one();
        if let Some(thread) = self.server.thread.take() {
            let _ = thread.join();
        }
        // All named destination/session owners retired in the server thread. No GUI source
        // namespace, reservation, pin, cleanup hook or release message exists in this owner.
    }
}
fn bind_loopback() -> Result<(TcpListener, std::net::SocketAddr), HostError> {
    let listener = TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))?;
    listener.set_nonblocking(true)?;
    let address = listener.local_addr()?;
    Ok((listener, address))
}
fn serve(
    listener: TcpListener,
    router: axum::Router,
    name: &str,
    stop: Arc<tokio::sync::Notify>,
) -> Result<ServerThread, HostError> {
    let stopped = Arc::clone(&stop);
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(4)
        .enable_all()
        .build()?;
    let thread = thread::Builder::new().name(name.into()).spawn(move || {
        runtime.block_on(async move {
            if let Ok(listener) = tokio::net::TcpListener::from_std(listener) {
                // HTTP requests are bounded and command-local; dropping this future also drops all
                // destination owners on orderly exit and unwinding. No process::exit/abort path.
                let server = axum::serve(listener, router).with_graceful_shutdown(async move {
                    stopped.notified().await;
                });
                let _ = server.await;
            }
        });
    })?;
    Ok(ServerThread {
        stop,
        thread: Some(thread),
    })
}
/// One shutdown latch shared by dispatch, HTTP waiters and the native runtime.
#[derive(Default)]
struct HostLifecycle {
    stopping: AtomicBool,
    // JA-1 S6 C3: a detached host's work ended and its owner fenced.
    detached_exit: AtomicBool,
    changed: tokio::sync::Notify,
    media_workers: Mutex<Vec<JoinHandle<()>>>,
}
impl HostLifecycle {
    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }
    fn stop(&self) {
        self.stopping.store(true, Ordering::Release);
        self.changed.notify_waiters();
    }
    /// The owner is already fenced; `WriterHost::wait` finishes the exit.
    fn request_detached_exit(&self) {
        self.detached_exit.store(true, Ordering::Release);
    }
    fn detached_exit_requested(&self) -> bool {
        self.detached_exit.load(Ordering::Acquire)
    }
    fn spawn_media(&self, work: impl FnOnce() + Send + 'static) -> std::io::Result<()> {
        let mut workers = self
            .media_workers
            .lock()
            .map_err(|_| std::io::Error::other("media owner unavailable"))?;
        if self.stopping() {
            return Err(std::io::Error::other("host is stopping"));
        }
        let mut index = 0;
        while index < workers.len() {
            if workers[index].is_finished() {
                let worker = workers.swap_remove(index);
                let _ = worker.join();
            } else {
                index += 1;
            }
        }
        workers.push(
            thread::Builder::new()
                .name("task-media-watch".into())
                .spawn(work)?,
        );
        Ok(())
    }
    fn join_media_workers(&self) {
        let workers = std::mem::take(
            &mut *self
                .media_workers
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        for worker in workers {
            let _ = worker.join();
        }
    }
    #[cfg(target_os = "linux")]
    async fn stopped(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.stopping() {
                return;
            }
            changed.await;
        }
    }
}
struct HttpState {
    lifecycle: Arc<HostLifecycle>,
    #[cfg(target_os = "linux")]
    runtime: Arc<studio_runtime::StudioRuntime>,
    issuer: Option<HostAuth>,
    stop: Arc<tokio::sync::Notify>,
    bootstrap: HostBootstrap,
    owner: Arc<Mutex<HostCommandOwner>>,
    ingress: Arc<tokio::sync::Semaphore>,
    lease_ingress: Arc<tokio::sync::Semaphore>,
}
fn check_headers(headers: &HeaderMap, bootstrap: &HostBootstrap) -> Result<(), StatusCode> {
    let value = |name| headers.get(name).and_then(|v| v.to_str().ok());
    if !bootstrap.auth.accepts(value("authorization")) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    if value("x-kinewright-project") != Some(bootstrap.endpoint.project.as_str())
        || value("x-kinewright-protocol") != Some("1")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(())
}
fn check_host_headers(headers: &HeaderMap, state: &HttpState) -> Result<String, StatusCode> {
    let value = |name| headers.get(name).and_then(|v| v.to_str().ok());
    if value("x-kinewright-project") != Some(state.bootstrap.endpoint.project.as_str())
        || value("x-kinewright-protocol") != Some("1")
    {
        return Err(StatusCode::FORBIDDEN);
    }
    let bearer = value("authorization").ok_or(StatusCode::UNAUTHORIZED)?;
    let owner = state
        .owner
        .lock()
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    owner
        .resolve_attachment(Some(bearer))
        .map_err(|_| StatusCode::UNAUTHORIZED)?;
    Ok(bearer.to_owned())
}
async fn host_request(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    let bearer = match check_host_headers(request.headers(), &state) {
        Ok(bearer) => bearer,
        Err(status) => return status.into_response(),
    };
    let Ok(permit) = Arc::clone(&state.ingress).try_acquire_owned() else {
        let mut response = json_response(&HostRefusal::busy());
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return response;
    };
    let Ok(bytes) = to_bytes(request.into_body(), HOST_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(request) = serde_json::from_slice::<HostRequest>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if request.protocol != HOST_PROTOCOL || request.project != state.bootstrap.endpoint.project {
        return StatusCode::FORBIDDEN.into_response();
    }
    if bytes.len() > request.command.ingress_bytes() {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    drop(bytes);
    #[cfg(target_os = "linux")]
    let permit = if waits_for_startup(&state, &bearer, &request) {
        // Recovery owns no command slot while this exact request waits. Reads,
        // Stop and Shutdown must remain available, and only one waiter is admitted.
        drop(permit);
        let queued = async {
            state.runtime.wait_for_startup().await?;
            #[cfg(any(test, feature = "test-util"))]
            state.runtime.before_startup_ingress();
            tokio::select! {
                biased;
                () = state.lifecycle.stopped() => Err(HostRefusal::stopping()),
                permit = Arc::clone(&state.ingress).acquire_owned() => {
                    permit.ok().filter(|_| !state.lifecycle.stopping())
                        .ok_or_else(HostRefusal::stopping)
                }
            }
        };
        match tokio::time::timeout(state.runtime.startup_wait_bound(), queued).await {
            Ok(Ok(permit)) => permit,
            Ok(Err(error)) => return startup_refusal(&error),
            Err(_) => {
                return startup_refusal(&HostRefusal::new(
                    "startup_wait_expired",
                    "Startup recovery is still running. Your request has not been dispatched.",
                ));
            }
        }
    } else {
        permit
    };
    if state.lifecycle.stopping() {
        return startup_refusal(&HostRefusal::stopping());
    }
    let reply = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let shutting_down = matches!(request.command, HostCommand::Shutdown);
        #[cfg(all(target_os = "linux", any(test, feature = "test-util")))]
        if matches!(request.command, HostCommand::ReviseCut { .. }) {
            state
                .runtime
                .recovery_phase(studio_runtime::RecoveryPhase::Dispatch);
        }
        #[cfg(all(target_os = "linux", any(test, feature = "test-util")))]
        if matches!(request.command, HostCommand::DispatchOrchestration { .. }) {
            state
                .runtime
                .recovery_phase(studio_runtime::RecoveryPhase::ControlDispatch);
        }
        #[cfg(all(target_os = "linux", any(test, feature = "test-util")))]
        if matches!(request.command, HostCommand::Status) {
            state.runtime.observe_status_request();
        }
        #[cfg(target_os = "linux")]
        let reply = if let HostCommand::Review(control) = &request.command {
            review_job::execute(&state.owner, &bearer, &request, control)
        } else {
            provider_readiness::execute(&state.owner, &bearer, request)
        };
        #[cfg(not(target_os = "linux"))]
        let reply = run_inputs::execute(&state.owner, &bearer, request);
        if shutting_down && reply.error.is_none() {
            finish_shutdown(
                &state.owner,
                #[cfg(target_os = "linux")]
                &state.runtime,
                &state.stop,
            );
        } else {
            #[cfg(target_os = "linux")]
            HostCommandOwner::join_retired_review_drivers(&state.owner);
            // ConfirmSwitch, ConfirmBarrier, Abandon and RescueTo thaw here.
            #[cfg(target_os = "linux")]
            HostCommandOwner::persist_stops_after_thaw(&state.owner);
            #[cfg(target_os = "linux")]
            state.runtime.update();
            // JA-1 S6 C3: a run this request retired may end a detached host.
            HostCommandOwner::poll_detached(&state.owner);
        }
        reply
    })
    .await;
    match reply {
        Ok(reply) => json_response(&reply),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
/// The half of `Shutdown` that runs with the owner lock released, after the
/// owner fenced: the fenced encode worker exits before the router drops the
/// owner and its project lock. The detached exit (JA-1 S6 C3) runs it too.
fn finish_shutdown(
    owner: &Mutex<HostCommandOwner>,
    #[cfg(target_os = "linux")] runtime: &studio_runtime::StudioRuntime,
    stop: &tokio::sync::Notify,
) {
    #[cfg(target_os = "linux")]
    HostCommandOwner::join_review_for_shutdown(owner);
    #[cfg(not(target_os = "linux"))]
    let _ = owner;
    #[cfg(target_os = "linux")]
    runtime.request_stop();
    stop.notify_one();
}
#[cfg(target_os = "linux")]
fn waits_for_startup(state: &HttpState, bearer: &str, request: &HostRequest) -> bool {
    use crate::orchestration::orchestration_records::{OrchestrationCommand, RunAction};

    if matches!(request.command, HostCommand::ReviseCut { .. }) {
        return state.runtime.startup_pending();
    }
    matches!(&request.command, HostCommand::DispatchOrchestration { request }
        if matches!(&request.envelope.command, OrchestrationCommand::ControlRun(intent)
            if intent.action == RunAction::Continue))
        && state.runtime.startup_needs_probe_retry()
        && state.owner.lock().is_ok_and(|owner| {
            owner
                .authorize_request(Some(bearer), request)
                .is_ok_and(|(index, _, _)| owner.attachments[index].role == AttachmentRole::Editor)
        })
}
fn startup_refusal(error: &HostRefusal) -> Response {
    let mut response = json_response(error);
    *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
    response
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum BarrierCapacityDoor {
    PublishBarrier,
    ConfirmBarrier,
}
#[derive(Debug, Clone, Copy, Serialize)]
struct BarrierCapacityRef<'a> {
    door: BarrierCapacityDoor,
    client: &'a str,
    switch_generation: u64,
    checkpoint_ref: &'a ObjectRef,
    before_sha256: &'a str,
    after_sha256: &'a str,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    has_editor: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<u64>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecoveryCapacityNotice {
    door: BarrierCapacityDoor,
    client: String,
    switch_generation: u64,
    checkpoint_ref: ObjectRef,
    before_sha256: String,
    after_sha256: String,
    #[serde(default)]
    has_editor: bool,
    #[serde(default)]
    operation: Option<u64>,
}
impl RecoveryCapacityNotice {
    fn as_ref(&self) -> BarrierCapacityRef<'_> {
        BarrierCapacityRef {
            door: self.door,
            client: &self.client,
            switch_generation: self.switch_generation,
            checkpoint_ref: &self.checkpoint_ref,
            before_sha256: &self.before_sha256,
            after_sha256: &self.after_sha256,
            has_editor: self.has_editor,
            operation: self.operation,
        }
    }
}
struct CountingWriter(usize);
impl Write for CountingWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 = self
            .0
            .checked_add(buf.len())
            .ok_or_else(|| std::io::Error::other("request byte count overflow"))?;
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
#[derive(Serialize)]
#[serde(tag = "command", rename_all = "snake_case")]
enum BarrierCommandRef<'a> {
    PublishBarrier {
        barrier: &'a RecoveryBarrier,
    },
    ConfirmBarrier {
        barrier: &'a RecoveryBarrier,
        installed: &'a HostSnapshot,
    },
}
#[derive(Serialize)]
struct BarrierRequestRef<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    editor: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<u64>,
    protocol: u32,
    project: &'a str,
    roots: &'a SessionRoots,
    command: BarrierCommandRef<'a>,
}
fn write_barrier_request(
    writer: impl Write,
    project: &str,
    roots: &SessionRoots,
    editor: Option<&str>,
    operation: Option<u64>,
    door: BarrierCapacityDoor,
    selected: &RecoveryBarrier,
) -> Result<(), HostError> {
    let command = match door {
        BarrierCapacityDoor::PublishBarrier => {
            BarrierCommandRef::PublishBarrier { barrier: selected }
        }
        BarrierCapacityDoor::ConfirmBarrier => BarrierCommandRef::ConfirmBarrier {
            barrier: selected,
            installed: &selected.after,
        },
    };
    let request = BarrierRequestRef {
        editor,
        operation,
        protocol: HOST_PROTOCOL,
        project,
        roots,
        command,
    };
    serde_json::to_writer(writer, &request)?;
    Ok(())
}
fn exact_barrier_request_bytes(
    project: &str,
    roots: &SessionRoots,
    editor: Option<&str>,
    operation: Option<u64>,
    door: BarrierCapacityDoor,
    selected: &RecoveryBarrier,
) -> Result<usize, HostError> {
    let mut counter = CountingWriter(0);
    write_barrier_request(
        &mut counter,
        project,
        roots,
        editor,
        operation,
        door,
        selected,
    )?;
    Ok(counter.0)
}
async fn recovery_capacity_request(
    State(state): State<Arc<HttpState>>,
    request: Request,
) -> Response {
    let bearer = match check_host_headers(request.headers(), &state) {
        Ok(bearer) => bearer,
        Err(status) => return status.into_response(),
    };
    let roots = request
        .headers()
        .get("x-kinewright-roots")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| serde_json::from_str::<SessionRoots>(v).ok());
    let Some(roots) = roots else {
        return StatusCode::FORBIDDEN.into_response();
    };
    let Ok(bytes) = to_bytes(request.into_body(), HOST_ENVELOPE_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(notice) = serde_json::from_slice::<RecoveryCapacityNotice>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if state.lifecycle.stopping() {
        return startup_refusal(&HostRefusal::stopping());
    }
    let result = tokio::task::spawn_blocking(move || {
        let Ok(mut owner) = state.owner.lock() else {
            return StatusCode::INTERNAL_SERVER_ERROR;
        };
        match owner.note_barrier_capacity_refusal(&bearer, &roots, &notice) {
            Ok(()) => StatusCode::OK,
            Err(HostError::Refused(refusal)) if refusal.code == "role_refused" => {
                StatusCode::FORBIDDEN
            }
            Err(_) => StatusCode::CONFLICT,
        }
    })
    .await;
    match result {
        Ok(status) => status.into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
fn json_response(value: &impl Serialize) -> Response {
    match serde_json::to_vec(value) {
        Ok(bytes) => ([("content-type", "application/json")], bytes).into_response(),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
async fn mcp_request(State(state): State<Arc<HttpState>>, request: Request) -> Response {
    let bearer = match check_host_headers(request.headers(), &state) {
        Ok(bearer) => bearer,
        Err(status) => return status.into_response(),
    };
    let roots = request
        .headers()
        .get("x-kinewright-roots")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| serde_json::from_str::<SessionRoots>(v).ok());
    let Some(roots) = roots else {
        return StatusCode::FORBIDDEN.into_response();
    };
    if roots
        .read
        .iter()
        .chain(&roots.write)
        .any(|root| !state.bootstrap.roots.permits(root, false))
        || roots
            .write
            .iter()
            .any(|root| !state.bootstrap.roots.permits(root, true))
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    let Ok(permit) = Arc::clone(&state.ingress).try_acquire_owned() else {
        let mut response = json_response(&HostRefusal::busy());
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return response;
    };
    let Ok(bytes) = to_bytes(request.into_body(), HOST_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let id = value.get("id").cloned().unwrap_or(serde_json::Value::Null);
    let result = match value.get("method").and_then(serde_json::Value::as_str) {
        Some("initialize") => {
            serde_json::json!({"protocolVersion":"2025-03-26","capabilities":{"tools":{}},"serverInfo":{"name":"kinewright-writer-host","version":env!("CARGO_PKG_VERSION")}})
        }
        Some("notifications/initialized" | "notifications/cancelled") => serde_json::Value::Null,
        Some("ping") => serde_json::json!({}),
        Some("tools/list") => {
            serde_json::json!({"tools":[{"name":"host_command","description":"Read Studio state and control isolated agent sessions; manual mutation belongs to the editor attachment","inputSchema":{"type":"object","properties":{"command":{"type":"object"}},"required":["command"]}}]})
        }
        Some("tools/call") => {
            if value
                .pointer("/params/name")
                .and_then(serde_json::Value::as_str)
                != Some("host_command")
            {
                return json_response(
                    &serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown host tool"}}),
                );
            }
            let command = value
                .pointer("/params/arguments/command")
                .cloned()
                .and_then(|v| serde_json::from_value::<HostCommand>(v).ok());
            let Some(command) = command else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if !manual::connector_command(&command) {
                return StatusCode::FORBIDDEN.into_response();
            }

            let joined = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let request = HostRequest {
                    editor: None,
                    operation: None,
                    protocol: HOST_PROTOCOL,
                    project: state.bootstrap.endpoint.project.clone(),
                    roots,
                    command,
                };
                #[cfg(target_os = "linux")]
                {
                    Ok::<_, ()>(provider_readiness::execute(&state.owner, &bearer, request))
                }
                #[cfg(not(target_os = "linux"))]
                {
                    Ok::<_, ()>(run_inputs::execute(&state.owner, &bearer, request))
                }
            })
            .await;
            let Ok(Ok(reply)) = joined else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            serde_json::json!({"content":[{"type":"text","text":serde_json::to_string(&reply).unwrap_or_default()}],"structuredContent":reply,"isError":reply.error.is_some()})
        }
        _ => {
            return json_response(
                &serde_json::json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"unknown host method"}}),
            );
        }
    };
    json_response(&serde_json::json!({"jsonrpc":"2.0","id":id,"result":result}))
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case")]
enum SourceRequest {
    SnapshotProof {
        instance: String,
        source: BorrowedSourceDescriptor,
        snapshot: BorrowedSnapshotBinding,
    },
    Prove {
        instance: String,
        source: Option<BorrowedSourceDescriptor>,
        inputs: Option<ObjectRef>,
    },
    Read {
        instance: String,
        source: BorrowedSourceDescriptor,
        object: ObjectRef,
        offset: u64,
        length: usize,
    },
    Inspect {
        instance: String,
        source: BorrowedSourceDescriptor,
        path: std::path::PathBuf,
    },
}
#[derive(Serialize, Deserialize)]
struct SourceReply {
    bytes: Vec<u8>,
    destination: Option<HostDestination>,
    error: Option<HostRefusal>,
}
impl SourceReply {
    fn refused(e: impl Into<HostRefusal>) -> Self {
        Self {
            bytes: vec![],
            destination: None,
            error: Some(e.into()),
        }
    }
}
struct SourceState {
    bootstrap: HostBootstrap,
    reader: Mutex<Option<Box<dyn BorrowedSourceReader + Send>>>,
    context: Option<Box<dyn Fn() -> Result<(), BundleError> + Send + Sync>>,
    bound: Mutex<Option<String>>,
    ingress: Arc<tokio::sync::Semaphore>,
}
/// `BorrowedSourceService` uses `Weak` access to the actual GUI admission. This server has no
/// originating-close method; dropping it cannot clean source bytes or uncharge reservations.
pub struct SourceServer {
    bootstrap: HostBootstrap,
    _server: ServerThread,
}
impl SourceServer {
    pub fn start(reader: impl BorrowedSourceReader + Send + 'static) -> Result<Self, HostError> {
        Self::start_inner(Some(Box::new(reader)), None)
    }
    /// For named GUI handover with no temporary source objects. The callback must verify the
    /// actual originating context; a different host runtime can never reuse its initial claim.
    pub fn start_context(
        verify: impl Fn() -> Result<(), BundleError> + Send + Sync + 'static,
    ) -> Result<Self, HostError> {
        Self::start_inner(None, Some(Box::new(verify)))
    }
    fn start_inner(
        reader: Option<Box<dyn BorrowedSourceReader + Send>>,
        context: Option<Box<dyn Fn() -> Result<(), BundleError> + Send + Sync>>,
    ) -> Result<Self, HostError> {
        let (listener, address) = bind_loopback()?;
        let bootstrap = HostBootstrap {
            endpoint: HostEndpoint {
                address,
                project: "gui-source".into(),
                protocol: HOST_PROTOCOL,
            },
            auth: HostAuth::generate()?,
            roots: SessionRoots::default(),
        };
        let state = Arc::new(SourceState {
            bootstrap: bootstrap.clone(),
            reader: Mutex::new(reader),
            context,
            bound: Mutex::new(None),
            ingress: Arc::new(tokio::sync::Semaphore::new(1)),
        });
        let router = axum::Router::new()
            .route("/source", post(source_request))
            .with_state(state);
        Ok(Self {
            bootstrap,
            _server: serve(
                listener,
                router,
                "kinewright-source-reads",
                Arc::new(tokio::sync::Notify::new()),
            )?,
        })
    }
    #[must_use]
    pub fn bootstrap(&self) -> HostBootstrap {
        self.bootstrap.clone()
    }
}
async fn source_request(State(state): State<Arc<SourceState>>, request: Request) -> Response {
    if let Err(status) = check_headers(request.headers(), &state.bootstrap) {
        return status.into_response();
    }
    let Ok(permit) = Arc::clone(&state.ingress).try_acquire_owned() else {
        let mut response = json_response(&HostRefusal::busy());
        *response.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return response;
    };
    let Ok(bytes) = to_bytes(request.into_body(), SOURCE_BODY_BYTES).await else {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    };
    let Ok(request) = serde_json::from_slice::<SourceRequest>(&bytes) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let reply = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let run = || -> Result<SourceReply, BundleError> {
            let instance = match &request {
                SourceRequest::Prove { instance, .. }
                | SourceRequest::SnapshotProof { instance, .. }
                | SourceRequest::Read { instance, .. }
                | SourceRequest::Inspect { instance, .. } => instance,
            };
            if instance.is_empty() || instance.len() > 64 {
                return Err(BundleError::Identity(
                    "invalid host attachment instance".into(),
                ));
            }
            let mut bound = state.bound.lock().map_err(|_| BundleError::Unsettled)?;
            if bound.as_ref().is_some_and(|original| original != instance) {
                return Err(BundleError::Identity(
                    "replacement host retention was not re-established".into(),
                ));
            }
            if bound.is_none() && !matches!(request, SourceRequest::Prove { .. }) {
                return Err(BundleError::Identity(
                    "source attachment requires owner proof first".into(),
                ));
            }
            let mut reader = state.reader.lock().map_err(|_| BundleError::Unsettled)?;
            let mut reply = SourceReply {
                bytes: vec![],
                destination: None,
                error: None,
            };
            match &request {
                SourceRequest::SnapshotProof {
                    source, snapshot, ..
                } => {
                    reader
                        .as_mut()
                        .ok_or(BundleError::Unsettled)?
                        .prove_snapshot(source, snapshot)?;
                }
                SourceRequest::Prove {
                    source: Some(source),
                    inputs: Some(inputs),
                    ..
                } => {
                    reader.as_mut().ok_or(BundleError::Unsettled)?.read_source(
                        source,
                        inputs,
                        0,
                        &mut [],
                    )?;
                }
                SourceRequest::Prove {
                    source: None,
                    inputs: None,
                    ..
                } => {
                    state.context.as_ref().ok_or_else(|| {
                        BundleError::Identity("no actual originating context proof".into())
                    })?()?;
                }
                SourceRequest::Prove { .. } => {
                    return Err(BundleError::Identity("incomplete source proof".into()));
                }
                SourceRequest::Read {
                    source,
                    object,
                    offset,
                    length,
                    ..
                } => {
                    if *length > SOURCE_READ_CHUNK_BYTES {
                        return Err(BundleError::Capacity("source read chunk"));
                    }
                    reply.bytes.resize(*length, 0);
                    let n = reader.as_mut().ok_or(BundleError::Unsettled)?.read_source(
                        source,
                        object,
                        *offset,
                        &mut reply.bytes,
                    )?;
                    if n > reply.bytes.len() {
                        return Err(BundleError::Identity("invalid source read length".into()));
                    }
                    reply.bytes.truncate(n);
                }
                SourceRequest::Inspect { source, path, .. } => {
                    let identity = reader
                        .as_mut()
                        .ok_or(BundleError::Unsettled)?
                        .inspect_destination(source, path)?;
                    reply.destination = Some(HostDestination {
                        path: identity.resolved_root,
                        parent_device: identity.parent_device,
                        parent_inode: identity.parent_inode,
                    });
                }
            }
            if bound.is_none() {
                *bound = Some(instance.clone());
            }
            Ok(reply)
        };
        run().unwrap_or_else(SourceReply::refused)
    })
    .await;
    match reply {
        Ok(reply) => json_response(&reply),
        Err(_) => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
struct RemoteSource {
    binding: HostSourceBinding,
    instance: String,
    client: HostClient,
    destination: Option<PinnedPath>,
}
impl RemoteSource {
    fn new(binding: HostSourceBinding, instance: &str) -> Result<Self, HostError> {
        let client = HostClient::connect(
            binding.callback.endpoint.clone(),
            binding.callback.auth.clone(),
            binding.callback.roots.clone(),
        )?;
        Ok(Self {
            binding,
            instance: instance.into(),
            client,
            destination: None,
        })
    }
    fn send(&self, request: &SourceRequest) -> Result<SourceReply, HostError> {
        let body = serde_json::to_vec(request)?;
        if body.len() > SOURCE_BODY_BYTES {
            return Err(HostRefusal::body_capacity(
                "request_capacity",
                body.len(),
                SOURCE_BODY_BYTES,
            )
            .into());
        }
        let reply: SourceReply = serde_json::from_slice(&self.client.post("source", &body)?)?;
        if let Some(ref error) = reply.error {
            return Err(error.clone().into());
        }
        Ok(reply)
    }
    fn prove(&mut self) -> Result<(), HostError> {
        self.send(&SourceRequest::Prove {
            instance: self.instance.clone(),
            source: self.binding.source.clone(),
            inputs: self.binding.inputs.clone(),
        })
        .map(|_| ())
    }
}
impl BorrowedSourceReader for RemoteSource {
    fn prove_snapshot(
        &mut self,
        source: &BorrowedSourceDescriptor,
        snapshot: &BorrowedSnapshotBinding,
    ) -> Result<(), BundleError> {
        self.send(&SourceRequest::SnapshotProof {
            instance: self.instance.clone(),
            source: source.clone(),
            snapshot: snapshot.clone(),
        })
        .map(|_| ())
        .map_err(|error| match &error {
            HostError::Refused(refusal) if refusal.code == "request_capacity" => {
                BundleError::Capacity("source request bytes")
            }
            _ => BundleError::Identity(error.to_string()),
        })
    }
    fn inspect_destination(
        &mut self,
        source: &BorrowedSourceDescriptor,
        path: &Path,
    ) -> Result<kinewright_project::namespace::NamespaceIdentity, BundleError> {
        let reply = self
            .send(&SourceRequest::Inspect {
                instance: self.instance.clone(),
                source: source.clone(),
                path: path.into(),
            })
            .map_err(|e| BundleError::Identity(e.to_string()))?;
        let target = reply.destination.ok_or_else(|| {
            BundleError::Identity("missing actual owner destination admission".into())
        })?;
        let held = self
            .destination
            .as_ref()
            .ok_or_else(|| BundleError::Identity("missing host destination pin".into()))?;
        if !held
            .matches(&target)
            .map_err(|e| BundleError::Identity(e.to_string()))?
        {
            return Err(BundleError::Identity(
                "destination differs from the host's admitted native parent".into(),
            ));
        }
        Ok(kinewright_project::namespace::NamespaceIdentity {
            resolved_root: target.path,
            parent_device: target.parent_device,
            parent_inode: target.parent_inode,
        })
    }
    fn read_source(
        &mut self,
        source: &BorrowedSourceDescriptor,
        object: &ObjectRef,
        offset: u64,
        buffer: &mut [u8],
    ) -> Result<usize, BundleError> {
        if buffer.len() > SOURCE_READ_CHUNK_BYTES {
            return Err(BundleError::Capacity("source read chunk"));
        }
        let reply = self
            .send(&SourceRequest::Read {
                instance: self.instance.clone(),
                source: source.clone(),
                object: object.clone(),
                offset,
                length: buffer.len(),
            })
            .map_err(|_| {
                BundleError::Identity(
                    "retention was not re-established by the originating source owner".into(),
                )
            })?;
        if reply.bytes.len() > buffer.len() {
            return Err(BundleError::Identity("source reply exceeds request".into()));
        }
        buffer[..reply.bytes.len()].copy_from_slice(&reply.bytes);
        Ok(reply.bytes.len())
    }
}

/// The same serialized command owner used by HTTP. Public for scoped observations of real IO;
/// it creates no transport or background worker until a session is explicitly requested.
#[allow(
    clippy::struct_excessive_bools,
    reason = "retention, choice, stream recovery and switch confirmation are independent existing lifecycle gates"
)]
pub struct HostCommandOwner {
    lifecycle: Arc<HostLifecycle>,
    #[cfg(all(test, target_os = "linux"))]
    preparation_fault: Option<task_preparation::PreparationCheckpoint>,
    runtime_owner: std::sync::Weak<Mutex<HostCommandOwner>>,
    #[cfg(all(feature = "te1-eval", target_os = "linux"))]
    evaluation_observer: crate::te1_eval::observe::ObserverSlot,
    #[cfg(target_os = "linux")]
    native_recovery_status: Option<String>,
    #[cfg(target_os = "linux")]
    native_readiness_checks:
        Option<Arc<dyn crate::orchestration::adapters::ConnectorRuntimeChecks + Send + Sync>>,
    #[cfg(target_os = "linux")]
    #[cfg(any(test, feature = "test-util"))]
    fixture_director: bool,
    #[cfg(all(target_os = "linux", any(test, feature = "test-util")))]
    qualification_director: Option<&'static crate::orchestration::adapters::ConnectorSpecification>,
    #[cfg(all(target_os = "linux", any(test, feature = "test-util")))]
    qualification_stop: Option<Arc<qualification_gate::MergeStopGate>>,
    #[cfg(target_os = "linux")]
    native_recovery_pending: bool,
    #[cfg(target_os = "linux")]
    recovery_only: bool,
    hooks: orchestration::Hooks,
    attachments: Vec<auth::Attachment>,
    next_attachment_id: u64,
    #[cfg(test)]
    dispatches: u64,
    foreground_owner: Option<manual::ForegroundOwner>,
    pending_read_pin: Option<auth::ReadPin>,
    voice_payload: Option<(
        Vec<u8>,
        kinewright_project::storage_budget::StorageReservation,
    )>,
    #[cfg(target_os = "linux")]
    review_runtime: review_job::ReviewRuntime,
    review_stills: review_stills::ServedReviewStills,
    voice_jobs: BTreeMap<kinewright_project::studio_records::NoteId, voice::Job>,
    retiring_voice_tasks: Vec<voice::Task>,
    prepared_owned_media: Option<kinewright_project::owned_inputs::PreparedOwnedMedia>,
    confirmed_switch: Option<switch::SwitchConfirmation>,
    pending_switch: Option<kinewright_project::receipts::CommandEnvelope>,
    switch_frozen: bool,
    config: HostConfig,
    owner: Option<Ja1EditingSession>,
    initial_core: Core,
    pins: Vec<PinnedPath>,
    remote: Option<RemoteSource>,
    instance: String,
    retention_proven: bool,
    choice: Option<Choice>,
    recovery_choice: bool,
    foreground_history: Option<kinewright_project::operation_history::SnapshotIdentity>,

    admitted: BTreeMap<std::path::PathBuf, PinnedPath>,
    message: String,
    sessions: BTreeMap<u64, HostOwnedSession>,
    next_session: u64,
    manual: Option<kinewright_project::editing_session::ManualAuthority>,
    #[cfg(all(target_os = "linux", feature = "test-util"))]
    manual_root_fault: Option<(&'static str, usize)>,
    next_manual_generation: u64,
    recovering: bool,
    // JA-1 S6 C3: the GUI explicitly detached; only a reattach clears it.
    detached: bool,
    recovery_capacity_frozen: bool,
    recovery: Option<RecoveryBarrier>,
    recovery_request: Option<String>,
    foreground_reply: Option<(String, u64, [u8; 32], HostReply)>,
    confirmed_recovery: Option<([u8; 32], HostReply)>,
}
enum Choice {
    Rescue {
        selection: Box<RescueSelection>,
        consent: RescueConsent,

        omission: bool,
    },
    Remove {
        branch: BranchId,
        root: String,
    },
    Forget {
        point: ObjectRef,
        root: String,
    },
    Release(std::path::PathBuf),
}
// Only the checked, immutable snapshot may skip repeated digest and capacity scans.
struct VerifiedHostSnapshot(HostSnapshot);
struct BootstrapRetirement;
impl VerifiedHostSnapshot {
    fn new(snapshot: HostSnapshot) -> Result<Self, HostError> {
        snapshot.verify()?;
        Ok(Self(snapshot))
    }
}
impl HostCommandOwner {
    pub fn open(config: HostConfig) -> Result<Self, HostError> {
        Self::open_in_pool(
            config,
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
        )
    }
    fn open_in_pool(
        mut config: HostConfig,
        pool: &kinewright_project::operation_history::HistoryPool,
    ) -> Result<Self, HostError> {
        if config.project.is_empty() || config.project.len() > 256 {
            return Err(
                HostRefusal::new("project_refused", "bounded project identity required").into(),
            );
        }
        config.roots = config.roots.canonicalize()?;
        let bootstrap_snapshot = match &mut config.origin {
            HostOrigin::Gui {
                initial_snapshot, ..
            } => Some(VerifiedHostSnapshot::new(
                initial_snapshot
                    .take()
                    .ok_or_else(|| HostError::Protocol("GUI bootstrap snapshot required".into()))?,
            )?),
            HostOrigin::Headless => None,
        };
        let mut nonce = [0_u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| HostError::Protocol("OS randomness unavailable".into()))?;
        let mut instance = String::with_capacity(nonce.len() * 2);
        for byte in nonce {
            write!(&mut instance, "{byte:02x}")
                .map_err(|_| HostError::Protocol("host instance formatting failed".into()))?;
        }
        let mut remote = if let HostOrigin::Gui { retention, .. } = &config.origin {
            Some(RemoteSource::new(retention.clone(), &instance)?)
        } else {
            None
        };
        // Owner proof precedes namespace writer acquisition. The source service binds the first
        // runtime only; a new lock, PID, descriptor or project string cannot renew that proof.
        if let Some(remote) = &mut remote {
            remote
                .prove()
                .map_err(|_| HostRefusal::new("retention_lost", RETENTION_LOST))?;
            if let Some(initial_snapshot) = &bootstrap_snapshot
                && let Some(source) = remote.binding.source.clone()
            {
                remote.prove_snapshot(
                    &source,
                    &BorrowedSnapshotBinding::from_history(&initial_snapshot.0.history)?,
                )?;
            }
        }
        let mut pins = Vec::new();
        let owner = if let Some(path) = &config.path {
            let pin = PinnedPath::admit(path, &config.roots, &config.roots, true)?;
            let mut owner = Ja1EditingSession::open(&pin.io, pool)?;
            if let HostOrigin::Gui {
                expected_root_sha256,
                expected_project_id,
                ..
            } = &config.origin
            {
                if expected_root_sha256.as_deref() != Some(owner.root_sha256()?.as_str()) {
                    return Err(HostRefusal::new(
                        "checkpoint_changed",
                        "named handover checkpoint changed before writer acquisition",
                    )
                    .into());
                }
                let loaded = kinewright_project::bundle::LoadedBundle::read(&pin.io, pool)?;
                if expected_project_id.as_ref() != Some(&loaded.root()?.project_id) {
                    return Err(HostRefusal::new(
                        "project_refused",
                        "named handover project identity changed",
                    )
                    .into());
                }
            }
            owner.set_path_spelling(path);
            pins.push(pin);
            Some(owner)
        } else {
            None
        };
        let initial_core = if let Some(owner) = &owner {
            owner.core().clone()
        } else {
            Core::spawn(
                pool,
                kinewright_project::operation_history::Role::Ordinary,
                kinewright_project::operation_history::CreationOrigin {
                    branch: BranchId::fresh()?,
                    batch: kinewright_project::bundle_records::BatchId::fresh()?,
                },
                Document::default(),
            )
            .map_err(|e| HostError::Protocol(e.to_string()))?
        };
        let switch_frozen = owner
            .as_ref()
            .and_then(|o| o.current_switch_attachment().ok())
            .is_some_and(|a| a.switch_generation != 0);
        if switch_frozen && let Some(owner) = &owner {
            owner.freeze_manual_barrier()?;
        }
        let mut host = Self {
            lifecycle: Arc::default(),
            runtime_owner: std::sync::Weak::new(),
            #[cfg(all(feature = "te1-eval", target_os = "linux"))]
            evaluation_observer: Arc::default(),
            #[cfg(target_os = "linux")]
            native_recovery_status: None,
            #[cfg(target_os = "linux")]
            native_readiness_checks: None,
            #[cfg(all(test, target_os = "linux"))]
            preparation_fault: None,
            #[cfg(target_os = "linux")]
            #[cfg(any(test, feature = "test-util"))]
            fixture_director: false,
            #[cfg(all(target_os = "linux", any(test, feature = "test-util")))]
            qualification_director: None,
            #[cfg(all(target_os = "linux", any(test, feature = "test-util")))]
            qualification_stop: None,
            #[cfg(target_os = "linux")]
            native_recovery_pending: false,
            #[cfg(target_os = "linux")]
            recovery_only: false,
            hooks: orchestration::Hooks::default(),
            attachments: Vec::new(),
            next_attachment_id: 1,
            #[cfg(test)]
            dispatches: 0,
            foreground_owner: None,
            pending_read_pin: None,
            voice_payload: None,
            #[cfg(target_os = "linux")]
            review_runtime: review_job::ReviewRuntime::notifying(config.desktop_notifications),
            review_stills: review_stills::ServedReviewStills::default(),
            voice_jobs: BTreeMap::new(),
            retiring_voice_tasks: Vec::new(),
            prepared_owned_media: None,
            pending_switch: None,
            confirmed_switch: None,
            switch_frozen,
            config,
            owner,
            initial_core,
            pins,
            remote,
            instance,
            retention_proven: true,
            choice: None,
            recovery_choice: false,
            foreground_history: None,

            admitted: BTreeMap::new(),
            message: "Authenticated writer attachment. Saved means a verified durable save.".into(),
            sessions: BTreeMap::new(),
            next_session: 1,
            manual: None,
            #[cfg(all(target_os = "linux", feature = "test-util"))]
            manual_root_fault: None,
            next_manual_generation: 1,
            recovering: false,
            detached: false,
            recovery_capacity_frozen: false,
            recovery: None,
            recovery_request: None,
            foreground_reply: None,
            confirmed_recovery: None,
        };
        // Initial attachment seeds the one validation shadow before it can serve sessions.
        // This is a bootstrap snapshot, not the C9 continuous manual stream.
        if let Some(initial_snapshot) = bootstrap_snapshot {
            host.install_verified(initial_snapshot)?;
        }
        // The review job reconciles on the reopen thread once the project
        // thaws (`review_job::resume_after_open`), never here: a switch, native
        // recovery or a recovery-only owner is not settled yet.
        Ok(host)
    }
    #[cfg(feature = "eval-harness")]
    pub fn restrict_manual_limits_probe(&mut self, limits: StorageLimits) -> Result<(), HostError> {
        self.owner_mut()?.restrict_manual_limits_probe(limits)?;
        Ok(())
    }
    fn owner(&self) -> Result<&Ja1EditingSession, HostError> {
        self.owner.as_ref().ok_or_else(|| {
            HostRefusal::new("project_not_saved", "choose a first-save destination").into()
        })
    }
    fn owner_mut(&mut self) -> Result<&mut Ja1EditingSession, HostError> {
        self.owner.as_mut().ok_or_else(|| {
            HostRefusal::new("project_not_saved", "choose a first-save destination").into()
        })
    }
    fn core(&self) -> &Core {
        self.owner
            .as_ref()
            .map_or(&self.initial_core, Ja1EditingSession::core)
    }
    fn prove_retention(&mut self) -> Result<(), HostError> {
        if !self.retention_proven {
            return Err(HostRefusal::new("retention_lost", RETENTION_LOST).into());
        }
        if let Some(remote) = &mut self.remote
            && remote.prove().is_err()
        {
            self.retention_proven = false;
            self.message = RETENTION_LOST.into();
            return Err(HostRefusal::new("retention_lost", RETENTION_LOST).into());
        }
        Ok(())
    }
    fn install(&mut self, snapshot: HostSnapshot) -> Result<(), HostError> {
        self.install_verified(VerifiedHostSnapshot::new(snapshot)?)
    }
    fn install_verified(&mut self, snapshot: VerifiedHostSnapshot) -> Result<(), HostError> {
        let VerifiedHostSnapshot(snapshot) = snapshot;
        let branch = snapshot.history.branch.clone();
        let revision = snapshot.history.revision;
        // A wire identity is a claim until the body has crossed semantic replay.
        // Consume that token once; comparing peers never needs a local capture.
        let validated = snapshot
            .history
            .validate(self.core().history_pool())
            .map_err(BundleError::from)?;
        let identity = validated.identity();
        let matches = self
            .core()
            .snapshot_identity()
            .map_err(|e| HostError::Protocol(e.to_string()))?
            == identity
            && self
                .core()
                .creation_branch()
                .map_err(|e| HostError::Protocol(e.to_string()))?
                == branch
            && self
                .core()
                .change_id()
                .map_err(|e| HostError::Protocol(e.to_string()))?
                .revision
                == revision;
        if self.manual.is_some() && !matches {
            return Err(HostRefusal::new(
                "manual_stream_required",
                "accepted edits must arrive through the manual history stream",
            )
            .into());
        }
        if let Some(owner) = &mut self.owner {
            if !matches {
                owner.install_validated_host_snapshot(validated, branch, revision)?;
            }
        } else {
            let installed = Core::open(validated, branch, revision)
                .map_err(|e| HostError::Protocol(e.to_string()))?;
            // Dropping the placeholder's last handle only queues actor exit.
            // Release its complete lease before first-save admission can need
            // the live Core, a selected capture and its installation candidate.
            let attachment = self
                .initial_core
                .attach(&BootstrapRetirement)
                .map_err(|error| HostError::Protocol(error.to_string()))?;
            let previous = attachment
                .freeze(&BootstrapRetirement)
                .map_err(|error| HostError::Protocol(error.to_string()))?;
            attachment
                .retire(&BootstrapRetirement, previous)
                .map_err(|error| HostError::Protocol(error.to_string()))?;
            self.initial_core = installed;
        }
        self.foreground_history = Some(identity);
        Ok(())
    }
    fn snapshot_read_owner(&self) -> Option<(kinewright_project::bundle_records::ProjectId, u64)> {
        let owner = self.owner.as_ref()?;
        Some((owner.project_id().ok()?, owner.store().ok()?.owner_epoch()))
    }
    fn check_named_access(&self, roots: &SessionRoots, write: bool) -> Result<(), HostError> {
        for pin in &self.pins {
            if !roots.permits(&pin.anchor, write) {
                return Err(HostRefusal::roots("forwarded roots exclude the named project").into());
            }
        }
        Ok(())
    }
    fn require_open_command(&self, command: &HostCommand) -> Result<(), HostError> {
        if self.lifecycle.stopping()
            && !matches!(command, HostCommand::Status | HostCommand::Shutdown)
        {
            return Err(HostRefusal::new(
                "host_stopping",
                "The host is shutting down. Reopen the project before trying again.",
            )
            .into());
        }
        Ok(())
    }
    /// The owner half of `Shutdown`: fence, stop every session, say so.
    /// The detached exit (JA-1 S6 C3) runs the same steps.
    fn begin_shutdown(&mut self) {
        self.fence_shutdown();
        for session in self.sessions.values_mut() {
            session.stop();
        }
        self.message = "Host shutting down.".into();
    }
    fn fence_shutdown(&mut self) {
        self.lifecycle.stop();
        #[cfg(target_os = "linux")]
        {
            self.recovery_only = true;
            self.revoke_native_owner(None);
            self.review_runtime.cancel_for_shutdown();
        }
    }
    /// Errors stay typed in the reply; source retention loss is latched for the whole context.
    #[allow(
        clippy::needless_pass_by_value,
        reason = "The same owned request boundary serves HTTP ingress and scoped observer callers"
    )]
    fn execute(&mut self, command: HostCommand, roots: SessionRoots) -> HostReply {
        self.sweep_settled_run_actors();
        let previous_snapshot_owner = self.snapshot_read_owner();
        let mut reply = HostReply::default();
        let result = roots.canonicalize().and_then(|roots| {
            self.require_open_command(&command)?;
            let write = !matches!(
                command,
                HostCommand::ListVersions
                    | HostCommand::ReadEditorial { .. }
                    | HostCommand::ListFeedback
                    | HostCommand::ReadSnapshot { .. }
                    | HostCommand::ReadFeedback { .. }
                    | HostCommand::ResolveFeedback { .. }
                    | HostCommand::ReadFeedbackView { .. }
                    | HostCommand::ReadFeedbackEvidence { .. }
                    | HostCommand::ReadSubmittedBatch { .. }
                    | HostCommand::Attach
                    | HostCommand::CurrentAttachment
                    | HostCommand::SwitchReceipt { .. }
                    | HostCommand::Status
                    | HostCommand::ReadHistory
                    | HostCommand::SessionStatus { .. }
                    | HostCommand::Detach
                    | HostCommand::InterruptSession { .. }
                    | HostCommand::Shutdown
            );
            if write {
                #[cfg(target_os = "linux")]
                if self.recovery_only {
                    return Err(HostRefusal::new(
                        "recovery_only",
                        "this owner only reconciles retained execution",
                    )
                    .into());
                }
                self.prove_retention()?;
            }
            // Every named access honors the forwarded roots again. Its IO owner already holds
            // pinned descriptors; narrowed roots cannot retain an older wider authorization.
            self.check_named_access(&roots, write)?;
            self.execute_inner(command, &roots, &mut reply)
        });
        if let Err(error) = result {
            if self.recovering
                && let Some(owner) = &self.owner
            {
                let _ = owner.freeze_manual_barrier();
            }
            self.message = error.to_string();
            reply.error = Some(error.refusal());
        }
        let current_snapshot_owner = self.snapshot_read_owner();
        #[cfg(target_os = "linux")]
        self.revoke_native_owner(current_snapshot_owner.as_ref());
        // Save As or an open moved the editor: the source's review driver and
        // verification stop, and the request below joins the driver.
        #[cfg(target_os = "linux")]
        if let Some((previous, _)) = &previous_snapshot_owner
            && current_snapshot_owner
                .as_ref()
                .is_none_or(|(current, _)| current != previous)
        {
            self.review_runtime.leave_project(previous);
        }
        if reply.activation.is_some() || current_snapshot_owner != previous_snapshot_owner {
            for attachment in &mut self.attachments {
                attachment.snapshot_leases.clear();
            }
            self.voice_jobs.clear();
        }
        if reply.activation.is_some()
            || matches!(reply.saved.as_ref(), Some(saved) if self.manual.as_ref().is_some_and(|lease| self.owner().ok().and_then(|o| o.active_manual_project().ok()).as_ref() != Some(&lease.state.seed().project)) && !saved.root_sha256.is_empty())
        {
            self.manual = None;
        }
        if reply
            .activation
            .as_ref()
            .is_some_and(|a| matches!(a.kind, HostActivationKind::Rescue))
        {
            self.pending_switch = None;
            self.switch_frozen = false;
        }
        reply.status = self.status();
        reply
    }
    fn saved(
        &mut self,
        report: &BundleSaveReport,
        reply: &mut HostReply,
        foreground: bool,
    ) -> Result<(), HostError> {
        if self
            .manual
            .as_ref()
            .is_some_and(|authority| authority.lease().next_key.epoch != report.position.epoch)
        {
            self.manual = None;
        }
        let published: HostSaveReport = report.into();
        if foreground {
            // Exact publisher history, never a post-IO live Core read.
            let history = self.owner()?.published_history(report)?;
            if self
                .foreground_history
                .is_some_and(|identity| identity != history.identity())
            {
                // Save is a state-agreement boundary. Core alone owns folding.
                self.foreground_history = Some(history.identity());
            }
            reply.history = Some(history);
        }
        reply.saved = Some(published);
        Ok(())
    }
    fn copy_status(&mut self, status: &CopyStatus, reply: &mut HostReply) -> Result<(), HostError> {
        match status {
            CopyStatus::Committed(report) => self.saved(report, reply, true),
            CopyStatus::DurabilityUnknown => Err(BundleError::DurabilityUnknown.into()),
            CopyStatus::DefinitelyUnpublished => {
                Err(HostRefusal::new("definitely_unpublished", "save did not publish").into())
            }
            CopyStatus::CleanupPending { diagnostic } => {
                Err(BundleError::CleanupPending(diagnostic.clone()).into())
            }
            CopyStatus::CommittedWithError { diagnostic } => {
                Err(HostRefusal::new("committed_with_error", diagnostic).into())
            }
        }
    }
    fn accept_rescue_outcome(
        &mut self,
        outcome: RescueOutcome,
        destination: &Path,
        reply: &mut HostReply,
    ) -> Result<(), HostError> {
        if outcome.activated {
            self.initial_core = self.owner()?.core().clone();
            self.owner_mut()?.set_path_spelling(destination);
            if let CopyStatus::Committed(report) = &outcome.status {
                self.saved(report, reply, true)?;
                reply.activation = Some(HostActivation {
                    kind: HostActivationKind::Rescue,
                    history_sha256: report.history_sha256.clone(),
                });
            }
        }
        self.message = outcome.disclosure;
        if !outcome.activated && !matches!(outcome.status, CopyStatus::Committed(_)) {
            self.copy_status(&outcome.status, reply)?;
        }
        Ok(())
    }
    pub(super) fn recovery_frozen_message(&self, fallback: &'static str) -> &'static str {
        if self.recovery_capacity_frozen {
            RECOVERY_REOPEN
        } else {
            fallback
        }
    }
    fn note_barrier_capacity_refusal(
        &mut self,
        bearer: &str,
        wire_roots: &SessionRoots,
        notice: &RecoveryCapacityNotice,
    ) -> Result<(), HostError> {
        let index = self.resolve_attachment(Some(bearer))?;
        let grant = &self.attachments[index];
        if grant.role != AttachmentRole::Editor {
            return Err(HostRefusal::new(
                "role_refused",
                "command is outside this attachment role",
            )
            .into());
        }
        let canonical_roots = wire_roots.canonicalize()?;
        Self::check_narrowed_roots(&grant.roots, &canonical_roots)?;
        // `wire_roots` is the client-sent `x-kinewright-roots` spelling;
        // authority was checked on `canonical_roots` above, and `wire_roots`
        // is used only to measure the serialized wire request size.
        self.latch_barrier_capacity(notice.as_ref(), Some(wire_roots))
    }
    fn latch_barrier_capacity(
        &mut self,
        notice: BarrierCapacityRef<'_>,
        wire_roots: Option<&SessionRoots>,
    ) -> Result<(), HostError> {
        if !self.recovering {
            return Err(HostRefusal::new("history_changed", "no active recovery").into());
        }
        let Some(selected) = &self.recovery else {
            return Err(HostRefusal::new("history_changed", "no selected recovery").into());
        };
        if selected.client != notice.client
            || selected.switch_generation != notice.switch_generation
            || selected.checkpoint_ref != *notice.checkpoint_ref
            || selected.before.history_sha256 != notice.before_sha256
            || selected.after.history_sha256 != notice.after_sha256
        {
            return Err(HostRefusal::new(
                "history_changed",
                "recovery barrier differs from active recovery",
            )
            .into());
        }
        if notice.operation.is_some() && !notice.has_editor {
            return Err(HostRefusal::new(
                "history_changed",
                "foreground operation requires manual editor identity",
            )
            .into());
        }
        let before_bytes = selected.before.history.snapshot.escaped_body_bytes();
        let after_bytes = selected.after.history.snapshot.escaped_body_bytes();
        let cap = match notice.door {
            BarrierCapacityDoor::PublishBarrier => PUBLISH_BARRIER_SNAPSHOT_BYTES,
            BarrierCapacityDoor::ConfirmBarrier => CONFIRM_BARRIER_SNAPSHOT_BYTES,
        };
        let exceeds_snapshot_cap = before_bytes > cap || after_bytes > cap;
        let exceeds_request_cap = if exceeds_snapshot_cap {
            false
        } else if let Some(wire_roots) = wire_roots {
            exact_barrier_request_bytes(
                &self.config.project,
                wire_roots,
                notice.has_editor.then_some(selected.client.as_str()),
                notice.operation,
                notice.door,
                selected,
            )? > HOST_BODY_BYTES
        } else {
            false
        };
        if !exceeds_snapshot_cap && !exceeds_request_cap {
            return Err(HostRefusal::new(
                "history_changed",
                "active recovery barrier fits its capacity door",
            )
            .into());
        }
        self.recovery_capacity_frozen = true;
        Ok(())
    }
    fn execute_inner(
        &mut self,
        command: HostCommand,
        roots: &SessionRoots,
        reply: &mut HostReply,
    ) -> Result<(), HostError> {
        let close_session = matches!(&command, HostCommand::CloseSession { .. });
        if self.recovering
            && (!manual::connector_command(&command)
                || matches!(
                    command,
                    HostCommand::Metadata { .. }
                        | HostCommand::AdmitFeedbackEvidence { .. }
                        | HostCommand::AcknowledgeVoice { .. }
                        | HostCommand::StartTranscription { .. }
                        | HostCommand::ChooseTranscript { .. }
                ))
            && !matches!(
                command,
                HostCommand::BeginRecovery { .. }
                    | HostCommand::PublishBarrier { .. }
                    | HostCommand::ConfirmBarrier { .. }
                    | HostCommand::Shutdown
            )
        {
            return Err(HostRefusal::new(
                "recovery_frozen",
                self.recovery_frozen_message(
                    "Editing remains read-only until both Cores confirm the durable recovery result.",
                ),
            )
            .into());
        }
        if let Some((door, barrier)) = match &command {
            HostCommand::PublishBarrier { barrier } => {
                Some((BarrierCapacityDoor::PublishBarrier, barrier.as_ref()))
            }
            HostCommand::ConfirmBarrier { barrier, .. } => {
                Some((BarrierCapacityDoor::ConfirmBarrier, barrier.as_ref()))
            }
            _ => None,
        } && let Err(refusal) = command.check_snapshot_capacity()
        {
            let notice = BarrierCapacityRef {
                door,
                client: &barrier.client,
                switch_generation: barrier.switch_generation,
                checkpoint_ref: &barrier.checkpoint_ref,
                before_sha256: &barrier.before.history_sha256,
                after_sha256: &barrier.after.history_sha256,
                has_editor: false,
                operation: None,
            };
            let _ = self.latch_barrier_capacity(notice, None);
            return Err(refusal.into());
        }
        #[cfg(test)]
        {
            self.dispatches += 1;
        }
        match command {
            HostCommand::Review(_) => {
                return Err(BundleError::DurabilityUnsupported.into());
            }
            HostCommand::ReconcileTaskReceipt { .. }
            | HostCommand::IssueMetadataIssuer { .. }
            | HostCommand::DispatchOrchestration { .. }
            | HostCommand::ObserveRun { .. }
            | HostCommand::ReadExposureProposal { .. }
            | HostCommand::SaveExposureVersions { .. }
            | HostCommand::ResolveAttention { .. }
            | HostCommand::DecideRulebook { .. }
            | HostCommand::DetachForContinuation
            | HostCommand::ReviseCut { .. } => {
                return Err(HostRefusal::new(
                    "attachment_refused",
                    "resolved attachment required for hook dispatch",
                )
                .into());
            }
            HostCommand::Metadata { envelope, update } => {
                use kinewright_project::{
                    receipts::ReceiptLookup,
                    studio_records::{MetadataChange, MetadataScope, ReviseResult},
                };
                let scope = match &update.change {
                    MetadataChange::PublishSnapshot(_) => MetadataScope::Snapshot,
                    MetadataChange::SaveFeedback(_)
                    | MetadataChange::SaveVoice(_)
                    | MetadataChange::SubmitBatch { .. } => MetadataScope::Feedback,
                    MetadataChange::PublishComparison { .. }
                    | MetadataChange::RetainEditorial { .. }
                    | MetadataChange::ProposeRulebook(_)
                    | MetadataChange::DecideRulebook(_)
                    | MetadataChange::Orchestration { .. }
                    | MetadataChange::OrchestrationUpdate { .. } => {
                        return Err(HostRefusal::new(
                            "unsupported_command",
                            "orchestration dispatch belongs to H3",
                        )
                        .into());
                    }
                };
                let result = self
                    .owner_mut()?
                    .metadata_command(&envelope, scope, &update)?;
                reply.metadata = Some(match result {
                    ReceiptLookup::Committed(receipt) | ReceiptLookup::Retired(receipt) => receipt,
                    ReceiptLookup::IdPayloadConflict => {
                        return Err(HostRefusal::new(
                            "id_payload_conflict",
                            "metadata retry changed the original payload",
                        )
                        .into());
                    }
                    _ => return Err(BundleError::Unsettled.into()),
                });
                if matches!(update.change, MetadataChange::SubmitBatch { .. }) {
                    reply.revise_result = Some(ReviseResult::Waiting {
                        reason: "Feedback is saved. Revise cut starts its run.".into(),
                    });
                }
            }
            command @ (HostCommand::VoiceReceipt { .. }
            | HostCommand::AcknowledgeVoice { .. }
            | HostCommand::StartTranscription { .. }
            | HostCommand::VoiceStatus { .. }
            | HostCommand::ChooseTranscript { .. }
            | HostCommand::ReadVoiceRange { .. }) => self.voice_command(command, reply)?,
            HostCommand::AdmitFeedbackEvidence { kind, bytes } => {
                let sealed = self.owner_mut()?.admit_feedback_evidence(kind, &bytes)?;
                reply.feedback_evidence = Some(sealed.reference.clone());
                self.pending_read_pin = Some(auth::ReadPin {
                    roots: vec![sealed.reference.clone()],
                    pin: sealed.into_pin(),
                });
            }
            HostCommand::ListFeedback => {
                reply.feedback_index = Some((*self.owner()?.feedback_index()?).clone());
            }
            HostCommand::ReadEditorial { version } => {
                if let Some(key) = version {
                    reply.editorial_audit = self
                        .owner()?
                        .editorial_audit(&key)?
                        .map(|audit| (*audit).clone());
                    reply.review_annotations = self.owner()?.review_annotations(&key)?;
                    // JA-1 S6 C2: the receipt of the profile Studio labels.
                    reply.review_receipt =
                        kinewright_project::review_job::delivery::receipt_for_profile(
                            self.owner()?.review_receipts(&key)?,
                            kinewright_core::output_review::CoverageProfileId::OutputReviewV1,
                        );
                }
                reply.rulebook_proposal = self
                    .owner()?
                    .rulebook_proposal()?
                    .map(|(reference, proposal)| (reference, (*proposal).clone()));
            }
            HostCommand::ListVersions => {
                reply.versions = self.owner()?.studio_versions()?;
                // JA-1 S6 C4: and every version's seal receipts.
                reply.sealed_versions = self.owner()?.studio_sealed_versions()?;
            }
            HostCommand::LeaseSnapshot { .. }
            | HostCommand::LeaseCurrentEdit { .. }
            | HostCommand::SnapshotLeaseStatus { .. }
            | HostCommand::ReleaseSnapshot { .. } => {
                return Err(HostRefusal::new(
                    "attachment_required",
                    "snapshot lease requires attachment ownership",
                )
                .into());
            }
            HostCommand::ReadFeedbackView { revision } => {
                reply.feedback = Some(self.owner()?.read_feedback(&revision)?.revision);
            }
            HostCommand::ReadFeedbackEvidence { revision, evidence } => {
                let feedback = self.owner()?.read_feedback(&revision)?;
                if ![
                    &feedback.revision.original_text_ref,
                    &feedback.revision.strokes_ref,
                    &feedback.revision.frame_proof_ref,
                ]
                .contains(&&evidence)
                {
                    return Err(HostRefusal::new(
                        "private_evidence",
                        "only this revision's text, strokes and proof may be read",
                    )
                    .into());
                }
                reply.evidence_bytes =
                    Some(self.owner()?.store()?.read_evidence(&evidence)?.to_vec());
            }
            HostCommand::ReadSnapshot { key } => {
                let pinned = self.owner()?.read_snapshot(&key)?;
                reply.snapshot = Some(pinned.descriptor);
                self.pending_read_pin = Some(auth::ReadPin {
                    roots: pinned.roots,
                    pin: pinned.pin,
                });
            }
            HostCommand::ReadFeedback { reference } => {
                let pinned = self.owner()?.read_feedback(&reference)?;
                // The indexed revision's own bounded evidence, under its pin.
                let store = self.owner()?.store()?;
                reply.feedback_text =
                    Some((*store.read_evidence(&pinned.revision.original_text_ref)?).clone());
                reply.feedback_strokes =
                    Some((*store.read_evidence(&pinned.revision.strokes_ref)?).clone());
                reply.feedback = Some(pinned.revision);
                self.pending_read_pin = Some(auth::ReadPin {
                    roots: pinned.roots,
                    pin: pinned.pin,
                });
            }
            HostCommand::ResolveFeedback { revision, onto } => {
                let (mapping, pin) = self.resolve_feedback(&revision, &onto)?;
                reply.feedback_mapping = Some(mapping);
                self.pending_read_pin = Some(pin);
            }
            HostCommand::ReadSubmittedBatch { batch } => {
                let pinned = self.owner()?.read_submitted_batch(&batch)?;
                reply.submitted_batch = Some(pinned.batch);
                reply.submitted_revisions = pinned.revisions;
                self.pending_read_pin = Some(auth::ReadPin {
                    roots: pinned.roots,
                    pin: pinned.pin,
                });
            }
            HostCommand::PrepareSwitch { target } => self.prepare_switch(target, reply)?,
            HostCommand::Switch { envelope } => self.publish_switch(&envelope, reply)?,
            HostCommand::SwitchReceipt { envelope } => self.lookup_switch(&envelope, reply)?,
            HostCommand::CurrentAttachment => {
                reply.switch_attachment = Some(self.owner()?.current_switch_attachment()?);
            }
            HostCommand::ConfirmSwitch { client, installed } => {
                self.confirm_switch(client, &installed, reply)?;
            }
            HostCommand::BeginRecovery {
                client,
                frozen,
                pending,
            } => {
                self.begin_recovery(client, frozen.as_ref(), &pending, reply)?;
            }
            HostCommand::PublishBarrier { barrier } => self.publish_barrier(&barrier, reply)?,
            HostCommand::ConfirmBarrier { barrier, installed } => {
                self.confirm_barrier(&barrier, &installed, reply)?;
            }
            HostCommand::AcquireManual { client } => {
                let inputs = self.owner()?.manual_input_context()?;
                reply.manual_lease = Some(self.acquire_manual(client)?);
                reply.manual_inputs = Some(inputs);
            }
            HostCommand::PrepareOwnedMedia {
                client,
                path,
                asset_id,
                snapshot,
            } => {
                self.prepare_owned_media(&client, &path, asset_id, &snapshot, roots, reply)?;
            }
            HostCommand::PrepareVoiceTake {
                client,
                target,
                wav_base64,
                snapshot,
            } => {
                self.prepare_voice_take(&client, target, wav_base64, &snapshot, reply)?;
            }
            HostCommand::PrepareMediaInterpretation {
                client,
                operation,
                snapshot,
            } => {
                self.prepare_media_interpretation(&client, &operation, &snapshot, reply)?;
            }
            HostCommand::RefreshUnsavedInputs { binding, snapshot } => {
                self.refresh_unsaved_inputs(binding, snapshot)?;
                reply.unsaved_inputs_refreshed = true;
            }
            HostCommand::CommitHistory { client, messages } => {
                self.commit_history(&client, &messages, reply)?;
            }
            HostCommand::Attach | HostCommand::Status | HostCommand::Detach => {}
            HostCommand::AdmitDestination { destination } => {
                self.admit_person_destination(destination)?;
                self.message = "Chosen destination admitted under its pinned identity.".into();
            }
            HostCommand::ReadHistory => {
                reply.history = Some(
                    self.core()
                        .portable_history()
                        .map_err(|e| HostError::Protocol(e.to_string()))?,
                );
            }
            HostCommand::Save { snapshot } => {
                self.install(snapshot)?;
                let report = self.owner_mut()?.save_active()?;
                self.saved(&report, reply, true)?;
                self.message = format!("Saved {}.", report.path.display());
            }
            HostCommand::SaveAs {
                destination,
                snapshot,
            } => {
                self.owner()?.check_destination_change()?;
                let pin = self.admit_path(&destination, roots)?;
                self.install(snapshot)?;
                let inspection = self
                    .owner()?
                    .inspect_rescue_destination(&pin.inspected.path)?;
                let actual = inspection.identity()?;
                let target = HostDestination {
                    path: actual.resolved_root,
                    parent_device: actual.parent_device,
                    parent_inode: actual.parent_inode,
                };
                if !pin.matches(&target)? {
                    return Err(HostRefusal::roots(
                        "Save As target differs from the admitted native parent",
                    )
                    .into());
                }
                let status = self
                    .owner_mut()?
                    .save_as_admitted(&inspection, StorageLimits::default())?;
                self.owner_mut()?.set_path_spelling(&destination);
                self.keep_pin(pin);
                self.copy_status(&status, reply)?;
                self.message = format!("Saved {}.", destination.display());
            }
            HostCommand::FirstSave {
                destination,
                snapshot,
                source,
                inputs,
                callback,
            } => {
                if self.owner.is_some() {
                    return Err(BundleError::HistoryChanged.into());
                }
                let pin = self.admit_path(&destination, roots)?;
                let binding = HostSourceBinding {
                    source: Some(source.clone()),
                    inputs: Some(inputs.clone()),
                    callback,
                };
                if let Some(remote) = &self.remote {
                    if remote.binding.source.as_ref() != Some(&source)
                        || remote.binding.inputs.as_ref() != Some(&inputs)
                        || remote.binding.callback.endpoint.address
                            != binding.callback.endpoint.address
                    {
                        return Err(HostRefusal::new(
                            "retention_lost",
                            "first-save source differs from originating retained admission",
                        )
                        .into());
                    }
                } else {
                    let mut remote = RemoteSource::new(binding, &self.instance)?;
                    if remote.prove().is_err() {
                        self.retention_proven = false;
                        return Err(HostRefusal::new("retention_lost", RETENTION_LOST).into());
                    }
                    self.remote = Some(remote);
                }
                self.install(snapshot)?;
                let history = self
                    .initial_core
                    .portable_history()
                    .map_err(|e| HostError::Protocol(e.to_string()))?;
                let remote = self
                    .remote
                    .as_mut()
                    .ok_or_else(|| HostRefusal::new("retention_lost", RETENTION_LOST))?;
                // The project's no-follow inspector intentionally rejects proc-fd symlinks.
                // Its pathname comes from our actual held parent fd; every authenticated GUI
                // inspection must match this native pin, and the project compares its own pin
                // before the first mutation. No mutable caller alias is used for acquisition.
                remote.destination = Some(pin.duplicate()?);
                let copy = BundleCopy::first_save_borrowed(
                    &pin.inspected.path,
                    source,
                    remote,
                    &history,
                    &inputs,
                    StorageLimits::default(),
                    self.initial_core.history_pool(),
                )?;
                drop(history);
                let status = copy.status().clone();
                let mut owner =
                    Ja1EditingSession::from_borrowed_copy(copy, &self.initial_core, inputs)?;
                owner.set_path_spelling(&destination);
                self.owner = Some(owner);
                self.keep_pin(pin);
                self.copy_status(&status, reply)?;
                if let Some(history) = &reply.history
                    && self
                        .core()
                        .snapshot_identity()
                        .map_err(|error| HostError::Protocol(error.to_string()))?
                        != history.identity()
                {
                    return Err(BundleError::HistoryChanged.into());
                }
                self.message = format!("Saved {}.", destination.display());
            }
            HostCommand::Retry => {
                if self.hooks.pending.is_some() {
                    return Err(HostRefusal::new(
                        "orchestration_refused",
                        "original uncertain orchestration command must reconcile first",
                    )
                    .into());
                }
                if self.owner()?.has_prepared_selection() {
                    self.execute_inner(HostCommand::OpenRecovery, roots, reply)?;
                } else {
                    self.owner_mut()?.reconcile_active()?;
                    self.message = "Destination checked; current edits and their Saved baseline are unchanged.".into();
                }
            }
            HostCommand::PreviewRescue { snapshot } => {
                // An unresolved host publication already holds its exact actor/capture. Do not
                // replace that actor from a fresh GUI history during unknown reconciliation.
                if !self.owner()?.has_unresolved_publication() {
                    self.install(snapshot)?;
                }
                let owner = self.owner_mut()?;
                let probe = owner.probe_active()?.ok_or(BundleError::HistoryChanged)?;
                let capture = owner
                    .prepare_rescue(&probe)?
                    .ok_or(BundleError::HistoryChanged)?;
                let selection = owner.preview_rescue(capture, owner.store()?.limits().clone())?;
                self.message = format!(
                    "Save rescue copy with all Undo and Redo kept: {} unavailable recovery points omitted. {}",
                    selection.omissions().len(),
                    owner.rescue_handoff_disclosure(&selection)?
                );
                let consent = selection.consent();
                if let Some(Choice::Rescue {
                    selection: previous,
                    ..
                }) = self.choice.take()
                {
                    self.owner()?.cancel_rescue_selection(*previous)?;
                }
                self.choice = Some(Choice::Rescue {
                    selection: Box::new(selection),
                    consent,

                    omission: false,
                });
            }

            HostCommand::ConsentOmission => {
                let Some(Choice::Rescue {
                    selection, consent, ..
                }) = &mut self.choice
                else {
                    return Err(BundleError::HistoryChanged.into());
                };
                selection.consent_omission(consent)?;
                if let Some(Choice::Rescue { omission, .. }) = &mut self.choice {
                    *omission = true;
                }
            }
            HostCommand::RescueTo { destination } => {
                let pin = self.admit_path(&destination, roots)?;
                let inspection = self
                    .owner()?
                    .inspect_rescue_destination(&pin.inspected.path)?;
                let actual = inspection.identity()?;
                if actual.resolved_root != pin.inspected.path
                    || actual.parent_device != pin.inspected.parent_device
                    || actual.parent_inode != pin.inspected.parent_inode
                {
                    return Err(HostRefusal::roots(
                        "rescue target differs from the admitted native parent",
                    )
                    .into());
                }
                let Some(Choice::Rescue {
                    selection, consent, ..
                }) = self.choice.take()
                else {
                    return Err(BundleError::HistoryChanged.into());
                };
                let outcome = self
                    .owner_mut()?
                    .rescue(*selection, &consent, &inspection)?;
                #[cfg(all(test, target_os = "linux"))]
                c12_tests::observe_rescue(&outcome);
                self.keep_pin(pin);
                self.accept_rescue_outcome(outcome, &destination, reply)?;
            }
            HostCommand::Cancel => {
                self.recovery_choice = false;
                if let Some(Choice::Rescue { selection, .. }) = self.choice.take() {
                    self.owner()?.cancel_rescue_selection(*selection)?;
                }
                self.message = if self.owner()?.has_unresolved_publication() {
                    "Cancelled. Editing remains read-only while the publication is unresolved."
                } else {
                    "Cancelled. Current edits are unchanged."
                }
                .into();
            }
            HostCommand::PreviewRecovery { target, snapshot } => {
                self.install(snapshot)?;
                let target = match kinewright_project::bundle_recovery::RecoverySelection::from(
                    target.clone(),
                ) {
                    kinewright_project::bundle_recovery::RecoverySelection::WorkingBranch(
                        branch,
                    ) => kinewright_project::bundle_switch::SwitchTarget::WorkingBranch { branch },
                    kinewright_project::bundle_recovery::RecoverySelection::Checkpoint {
                        root,
                        branch,
                    } => {
                        kinewright_project::bundle_switch::SwitchTarget::Checkpoint { root, branch }
                    }
                };
                self.prepare_switch(target, reply)?;
                self.recovery_choice = true;
                let owner = self.owner()?;
                self.message = format!(
                    "Save current work, then open the selected point. {} {}",
                    owner.recovery_save_disclosure()?,
                    owner.selection_availability()?
                );
            }
            HostCommand::OpenRecovery => {
                if let Some(envelope) = self.pending_switch.clone() {
                    self.recovery_choice = false;
                    self.publish_switch(&envelope, reply)?;
                    return Ok(());
                }
                return Err(HostRefusal::new(
                    "switch_envelope",
                    "retry the original prepared switch envelope",
                )
                .into());
            }
            HostCommand::Abandon => {
                self.recovery_choice = false;
                let switching = self.pending_switch.is_some();
                if switching && !self.owner()?.has_unresolved_publication() {
                    let cut = self.owner()?.freeze_manual_barrier()?;
                    self.owner_mut()?.resume_manual_barrier(&cut)?;
                }
                self.message = self.owner_mut()?.abandon_recovery()?;
                self.pending_switch = None;
                self.switch_frozen = switching;
                if switching {
                    reply.switch_attachment = Some(self.owner()?.current_switch_attachment()?);
                }
            }
            HostCommand::PreviewRetirement { branch } => {
                self.message = self.owner()?.retirement_disclosure(&branch)?;
                self.choice = Some(Choice::Remove {
                    branch,
                    root: self.owner()?.root_sha256()?,
                });
            }
            HostCommand::RemoveBranch => {
                let Some(Choice::Remove { branch, root }) = self.choice.take() else {
                    return Err(BundleError::HistoryChanged.into());
                };
                let report = self
                    .owner_mut()?
                    .retire_working_branch(&branch, &root, true)?;
                self.saved(&report, reply, false)?;
                self.message = "Working branch removed. Independent recovery, readers and source holds may retain its bytes.".into();
            }
            HostCommand::PreviewForget => {
                let point = self
                    .owner()?
                    .acknowledged_recovery_point()?
                    .ok_or(BundleError::HistoryChanged)?;
                self.message = format!(
                    "Forget recovery point {}. Independent references may retain these bytes; this does not settle the original destination.",
                    point.sha256
                );
                self.choice = Some(Choice::Forget {
                    point,
                    root: self.owner()?.root_sha256()?,
                });
            }
            HostCommand::Forget => {
                let Some(Choice::Forget { point, root }) = self.choice.take() else {
                    return Err(BundleError::HistoryChanged.into());
                };
                let report = self
                    .owner_mut()?
                    .retire_rescue_recovery_point(&point, &root, true)?;
                self.saved(&report, reply, false)?;
                self.message =
                    "Recovery point explicitly forgotten. Independent references remain.".into();
            }
            HostCommand::Reconcile { destination } => {
                self.admit_existing(&destination, roots)?;
                let state = self
                    .owner_mut()?
                    .reconcile_retained_destination(&destination)?;
                self.message = format!(
                    "Destination {state:?}; current edits and Saved baseline are unchanged. A late committed copy does not activate editing."
                );
            }
            HostCommand::PreviewRelease { destination } => {
                self.admit_existing(&destination, roots)?;
                self.message = "Release a completed destination for a separate editable open. This does not switch editing or release originating source retention.".into();
                self.choice = Some(Choice::Release(destination));
            }
            HostCommand::Release => {
                let Some(Choice::Release(path)) = self.choice.take() else {
                    return Err(BundleError::HistoryChanged.into());
                };
                // A finished review worker retires first, so its stage is
                // swept while this process still holds the copy's lock.
                #[cfg(target_os = "linux")]
                if !self.settlement_owned_elsewhere() && !self.review_writes_frozen() {
                    let _ = self.retire_review_worker();
                }
                self.owner_mut()?.release_completed_capture(&path)?;
                self.message =
                    "Completed capture owner released. Originating source retention is unchanged."
                        .into();
            }
            HostCommand::SaveSession { branch } | HostCommand::CloseSession { branch } => {
                let close = close_session;
                let (_, mut guard) = self
                    .owner()?
                    .durable_sessions()
                    .into_iter()
                    .find(|(_, g)| g.branch_id() == &branch)
                    .ok_or(BundleError::HistoryChanged)?;
                if close {
                    for session in self
                        .sessions
                        .values_mut()
                        .filter(|s| s.branch.as_ref() == Some(&branch))
                    {
                        session.stop();
                    }
                }
                self.owner_mut()?.persist_durable_branch(&mut guard)?;
                if close {
                    self.owner_mut()?.close_durable_branch(&guard)?;
                }
                self.message = "Session saved; retirement eligibility rechecked.".into();
            }
            HostCommand::StartScripted { turns, prompts } => {
                if turns.len() > 64
                    || prompts.len() > 64
                    || turns.iter().any(|t| t.pause > Duration::from_secs(30))
                {
                    return Err(HostRefusal::new(
                        "capacity",
                        "script exceeds bounded host session capacity",
                    )
                    .into());
                }
                let driver = crate::ScriptedDriver::new(turns);
                let session =
                    self.start_session(driver, HostSessionConfig::default(), Some(prompts))?;
                reply.session = Some(self.session_status(session)?);
            }
            HostCommand::ReopenScripted {
                branch,
                base,
                turns,
                prompts,
            } => {
                if turns.len() > 64
                    || prompts.len() > 64
                    || turns.iter().any(|t| t.pause > Duration::from_secs(30))
                {
                    return Err(HostRefusal::new(
                        "capacity",
                        "script exceeds bounded host session capacity",
                    )
                    .into());
                }
                let driver = crate::ScriptedDriver::new(turns);
                let session = self.start_registered_session(
                    driver,
                    HostSessionConfig::default(),
                    Some(prompts),
                    Some((branch, base)),
                )?;
                reply.session = Some(self.session_status(session)?);
            }
            HostCommand::StartSession { .. } => {
                return Err(HostRefusal::new(
                    "provider_unqualified",
                    "This provider is not ready for Studio. Your notes are saved.",
                )
                .into());
            }
            HostCommand::SendMessage { session, message } => {
                let session = self
                    .sessions
                    .get_mut(&session)
                    .ok_or_else(|| HostRefusal::new("session_missing", "host session is absent"))?;
                if message.len() > 256 * 1024 {
                    return Err(
                        HostRefusal::new("capacity", "prompt exceeds command capacity").into(),
                    );
                }
                session
                    .prompts
                    .as_ref()
                    .ok_or_else(|| HostRefusal::new("session_closed", "host session is closed"))?
                    .try_send(message)
                    .map_err(|_| {
                        HostRefusal::new(
                            "session_backpressure",
                            "host session prompt queue is full or closed",
                        )
                    })?;
                if let Ok(mut state) = session.state.lock() {
                    state.running = true;
                }
            }
            HostCommand::InterruptSession { session } => {
                self.sessions
                    .get_mut(&session)
                    .ok_or_else(|| HostRefusal::new("session_missing", "host session is absent"))?
                    .stop();
            }
            HostCommand::SessionStatus { session } => {
                reply.session = Some(self.session_status(session)?);
            }
            HostCommand::Shutdown => {
                // JA-1 S6 C3: a review or a sealed save outlives the GUI only
                // through Detach; Shutdown never kills one. The more specific refusal
                // comes first: the person sees what their close would stop.
                #[cfg(target_os = "linux")]
                if self.review_retained() {
                    let saving = matches!(
                        self.review_runtime.sealed_save_status(),
                        Some(
                            kinewright_project::review_job::delivery::SealedSaveStatus::Saving { .. }
                        )
                    );
                    return Err(HostRefusal::new(
                        "review_retained",
                        if saving {
                            "the delivered cut is still saving; detach the GUI or stop the save before closing its source"
                        } else {
                            "an output review is running; detach the GUI or stop the review before closing its source"
                        },
                    )
                    .into());
                }
                if self.hooks.runs.values().any(|run| run.continuable) {
                    return Err(HostRefusal::new(
                        "continuation_required",
                        "detach the GUI or Stop and settle the run before closing its source",
                    )
                    .into());
                }
                self.begin_shutdown();
            }
        }
        Ok(())
    }
    fn keep_pin(&mut self, pin: PinnedPath) {
        if !self
            .pins
            .iter()
            .any(|old| old.display == pin.display && old.inspected.path == pin.inspected.path)
        {
            self.pins.push(pin);
        }
    }
    fn admitted_roots(&self) -> SessionRoots {
        let mut roots = self.config.roots.clone();
        for pin in self.admitted.values() {
            let parent = &pin.anchor;
            if !roots.write.iter().any(|root| parent.starts_with(root)) {
                roots.write.push(parent.clone());
            }
        }
        roots
    }
    fn admit_path(&self, path: &Path, roots: &SessionRoots) -> Result<PinnedPath, HostError> {
        if self.pins.len() >= 64 && !self.pins.iter().any(|pin| pin.display == path) {
            return Err(HostRefusal::new("capacity", "named destination capacity reached").into());
        }
        if let Some(pin) = self.admitted.get(path) {
            if !roots.permits(&pin.anchor, true) {
                return Err(
                    HostRefusal::roots("forwarded roots exclude chosen destination").into(),
                );
            }
            return pin.duplicate();
        }
        PinnedPath::admit(path, &self.config.roots, roots, true)
    }
    fn admit_person_destination(&mut self, path: std::path::PathBuf) -> Result<(), HostError> {
        if !matches!(&self.config.origin, HostOrigin::Gui { .. }) {
            return Err(HostRefusal::new(
                "gui_route_required",
                "destination admission requires the originating GUI attachment",
            )
            .into());
        }
        if self.admitted.contains_key(&path) {
            return Ok(());
        }
        if self.admitted.len() >= 32
            || self.admitted_roots().read.len() + self.admitted_roots().write.len() >= 64
        {
            return Err(
                HostRefusal::new("capacity", "destination admission capacity reached").into(),
            );
        }
        if !matches!(&self.choice, Some(Choice::Rescue { .. }))
            && let Some(owner) = &self.owner
        {
            owner.check_destination_change()?;
        }
        // A read-only broad scope is used only to form this person's exact pinned target;
        // it is never installed as an agent root. The actual source owners inspect separation.
        let root = path
            .ancestors()
            .last()
            .filter(|root| root.is_absolute())
            .ok_or_else(|| HostRefusal::roots("absolute chosen destination required"))?
            .to_path_buf();
        let scope = SessionRoots {
            read: vec![],
            write: vec![root],
        };
        let pin = PinnedPath::admit(&path, &scope, &scope, true)?;
        let held = &pin.inspected;
        if let Some(owner) = &self.owner {
            let actual = owner.inspect_rescue_destination(&held.path)?.identity()?;
            if actual.resolved_root != held.path
                || actual.parent_device != held.parent_device
                || actual.parent_inode != held.parent_inode
            {
                return Err(HostRefusal::roots(
                    "destination owner inspection differs from host pin",
                )
                .into());
            }
        }
        if let Some(remote) = &mut self.remote
            && let Some(source) = remote.binding.source.clone()
        {
            remote.destination = Some(pin.duplicate()?);
            remote.inspect_destination(&source, &held.path)?;
        }
        self.admitted.insert(path, pin);
        Ok(())
    }
    fn admit_existing(&self, destination: &Path, roots: &SessionRoots) -> Result<(), HostError> {
        let _pin = self.admit_path(destination, roots)?;
        Ok(())
    }
    fn status(&self) -> HostStatus {
        let mut status = HostStatus {
            #[cfg(target_os = "linux")]
            native_runtime_status: self.native_recovery_status.clone(),
            continuation_runs: self
                .hooks
                .runs
                .values()
                .filter(|run| run.continuable)
                .count(),
            retention_proven: self.retention_proven,
            #[cfg(target_os = "linux")]
            sealed_save: self.review_runtime.sealed_save_status(),
            #[cfg(target_os = "linux")]
            review_active: self.review_active().unwrap_or(false),
            message: self.message.clone(),
            admitted_roots: self.admitted_roots(),
            choice: if self.recovery_choice {
                Some(HostChoiceKind::Recovery)
            } else {
                None
            },
            ..HostStatus::default()
        };
        #[cfg(target_os = "linux")]
        {
            let notify = self.review_runtime.notifier.status();
            status.notification_select = notify.select;
            status.notify_error = notify.error;
            status.notify_dropped = notify.dropped;
        }
        if let Some(owner) = &self.owner {
            status.project_id = owner.project_id().ok();
            status.playback_scope = owner
                .store()
                .ok()
                .map(|store| (store.owner_epoch(), owner.current_inputs_ref().clone()));
            status.manual_checkpoint = owner.manual_checkpoint_ref().ok();
            status.association = owner.association().map(|a| a.path().to_path_buf());
            status.saved_position = owner
                .association()
                .and_then(kinewright_project::editing_session::ActiveAssociation::saved_position);
            status.saved_digest = owner
                .association()
                .and_then(|a| a.saved_digest())
                .map(str::to_owned);
            status.frozen = self.switch_frozen
                || self.recovering
                || !self.retention_proven
                || owner.core().attachment_state() != Ok(AttachmentState::Live);
            status.prepared_selection = owner.has_prepared_selection();
            status.unresolved = owner.has_unresolved_publication();
            status.recovery_points = owner
                .list_recovery_points()
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect();
            status.branches = owner.list_working_branches().unwrap_or_default();
            let retained = owner.retained_task_discovery();
            status.retained_task_work = retained.work;
            status.retained_task_failures = retained.failures;
            status.retained_task_branches = retained.task_branches;
            status.retirement_candidates = owner.retirement_candidates().unwrap_or_default();
            status.destinations = owner
                .retained_destinations()
                .unwrap_or_default()
                .into_iter()
                .map(|(p, s)| (p, s.into()))
                .collect();
            status.close_disclosure = owner.close_disclosure().unwrap_or_else(|e| e.to_string());
            status.destination_change = owner
                .check_destination_change()
                .err()
                .map(|e| e.to_string());
            status.selection_availability = owner.selection_availability().unwrap_or_default();
            status.save_disclosure = owner.recovery_save_disclosure().unwrap_or_default();
        }
        if !self.retention_proven {
            status.frozen = true;
            status.message = RETENTION_LOST.into();
            status.destination_change = Some(RETENTION_LOST.into());
        } else if self.recovering && self.recovery_capacity_frozen {
            status.message = RECOVERY_REOPEN.into();
        }
        status.choice = match &self.choice {
            Some(Choice::Rescue { .. }) => Some(HostChoiceKind::Rescue),
            Some(Choice::Remove { .. }) => Some(HostChoiceKind::Remove),
            Some(Choice::Forget { .. }) => Some(HostChoiceKind::Forget),
            Some(Choice::Release(_)) => Some(HostChoiceKind::Release),
            None => status.choice,
        };
        if let Some(Choice::Rescue {
            selection,
            omission,
            ..
        }) = &self.choice
        {
            status.rescue_omission_required = !selection.omissions().is_empty();
            status.rescue_omission_accepted = *omission;
            status.rescue_omissions = selection
                .omissions()
                .iter()
                .map(|o| format!("{o:?}"))
                .collect();
        }
        #[cfg(target_os = "linux")]
        let recovery_pending = self.native_recovery_pending || self.recovery_only;
        #[cfg(not(target_os = "linux"))]
        let recovery_pending = false;
        status.recovery_readiness = if self.lifecycle.stopping() {
            RecoveryReadiness::Stopping
        } else if status.frozen || self.owner.is_none() || recovery_pending {
            RecoveryReadiness::Blocked
        } else {
            RecoveryReadiness::Ready
        };
        status
    }
}
impl Drop for HostCommandOwner {
    fn drop(&mut self) {
        for attachment in &self.attachments {
            attachment.alive.store(false, Ordering::Release);
        }
        for session in self.sessions.values_mut() {
            session.stop();
        }
    }
}

struct SessionState {
    events: VecDeque<HostAgentEvent>,
    bytes: usize,
    overflowed: bool,
    running: bool,
    stop: Option<String>,
}
struct HostOwnedSession {
    core: Core,
    branch: Option<BranchId>,
    prompts: Option<crossbeam_channel::Sender<String>>,
    cancel: Arc<AtomicBool>,
    counters: Arc<crate::SharedCounters>,
    state: Arc<Mutex<SessionState>>,
    thread: Option<JoinHandle<()>>,
}
impl HostOwnedSession {
    fn stop(&mut self) {
        self.cancel.store(true, Ordering::Release);
        self.prompts.take();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
impl Drop for HostOwnedSession {
    fn drop(&mut self) {
        self.stop();
    }
}
struct HostObserver {
    state: Arc<Mutex<SessionState>>,
}
fn bounded_text(text: &str, max: usize) -> String {
    let mut end = text.len().min(max);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}
impl crate::SessionObserver for HostObserver {
    fn on_event(&mut self, event: &AgentEvent) -> crate::SessionFlow {
        let (kind, text) = match event {
            AgentEvent::Text(text) => ("text", bounded_text(text, 64 * 1024)),
            AgentEvent::Error(text) => ("error", bounded_text(text, 64 * 1024)),
            AgentEvent::ToolCall { name, arguments } => (
                "tool_call",
                bounded_text(&format!("{name}: {arguments}"), 64 * 1024),
            ),
            AgentEvent::ToolResult { name, result } => (
                "tool_result",
                bounded_text(&format!("{name}: {result}"), 64 * 1024),
            ),
            AgentEvent::Cost {
                input_tokens,
                output_tokens,
                ..
            } => (
                "cost",
                format!("{input_tokens} input, {output_tokens} output tokens"),
            ),
            AgentEvent::Usage(_) => ("usage", String::new()),
            AgentEvent::Done => ("done", String::new()),
        };
        if let Ok(mut state) = self.state.lock() {
            if matches!(event, AgentEvent::Done) {
                state.running = false;
            }
            if state.events.len() >= 1024 || state.bytes + text.len() > 256 * 1024 {
                state.overflowed = true;
                return crate::SessionFlow::Stop(
                    "host event capacity reached; inspect the retained session".into(),
                );
            }
            state.bytes += text.len();
            state.events.push_back(HostAgentEvent {
                kind: kind.into(),
                text,
            });
        }
        crate::SessionFlow::Continue
    }
    fn on_tick(&mut self, _counters: &crate::SessionCounters) -> crate::SessionFlow {
        crate::SessionFlow::Continue
    }
}
impl HostCommandOwner {
    fn start_session(
        &mut self,
        driver: crate::ScriptedDriver,
        cfg: HostSessionConfig,
        scripted_prompts: Option<Vec<String>>,
    ) -> Result<u64, HostError> {
        self.start_registered_session(driver, cfg, scripted_prompts, None)
    }
    fn start_registered_session(
        &mut self,
        driver: crate::ScriptedDriver,
        cfg: HostSessionConfig,
        scripted_prompts: Option<Vec<String>>,
        reopen: Option<(BranchId, ObjectRef)>,
    ) -> Result<u64, HostError> {
        if reopen.is_some() && self.owner.is_none() {
            return Err(BundleError::HistoryChanged.into());
        }
        if self.sessions.len() >= 16 {
            return Err(HostRefusal::new("capacity", "host session limit reached").into());
        }
        if scripted_prompts
            .as_ref()
            .is_some_and(|p| p.iter().map(String::len).sum::<usize>() > 256 * 1024)
        {
            return Err(HostRefusal::new(
                "capacity",
                "script prompts exceed bounded command ingress",
            )
            .into());
        }
        let id = self.next_session;
        self.next_session = id
            .checked_add(1)
            .ok_or_else(|| HostRefusal::new("capacity", "host session identity exhausted"))?;
        let (core, branch) = if let Some(owner) = &mut self.owner {
            let name = format!("host-session-{id}");
            let guard = if let Some((branch, base)) = reopen {
                owner.reopen_durable_branch(
                    branch,
                    &base,
                    &name,
                    kinewright_project::editing_session::DurableBranchRole::Session,
                )?
            } else {
                owner.fork_durable_branch(
                    &name,
                    kinewright_project::editing_session::DurableBranchRole::Session,
                )?
            };
            (guard.core().clone(), Some(guard.branch_id().clone()))
        } else {
            let (core, _) = self
                .initial_core
                .fork(
                    kinewright_project::operation_history::Role::Task,
                    kinewright_project::operation_history::CreationOrigin {
                        branch: BranchId::fresh()?,
                        batch: kinewright_project::bundle_records::BatchId::fresh()?,
                    },
                    false,
                )
                .map_err(|e| HostError::Protocol(e.to_string()))?;
            (core, None)
        };
        let (prompts_tx, prompts_rx) = crossbeam_channel::bounded::<String>(1);
        let cancel = Arc::new(AtomicBool::new(false));
        let counters = Arc::new(crate::SharedCounters::default());
        let state = Arc::new(Mutex::new(SessionState {
            events: VecDeque::new(),
            bytes: 0,
            overflowed: false,
            running: scripted_prompts.is_some(),
            stop: None,
        }));
        let worker_state = Arc::clone(&state);
        let worker_cancel = Arc::clone(&cancel);
        let worker_counters = Arc::clone(&counters);
        let worker_core = core.clone();
        let project = self.config.project.clone();
        let roots = self.config.roots.clone();
        let data_dir = self.config.data_dir.clone();
        let thread = thread::Builder::new()
            .name(format!("kinewright-host-session-{id}"))
            .spawn(move || {
                let run = || -> Result<String, HostError> {
                    // Media is requested only by explicit session creation, never attach/proxy.
                    // Host-scoped MCP refuses every file/media operation until it has a pinned
                    // media input/output capability; roots alone do not make a bare path safe.
                    let media = Arc::new(LazyHostMedia::new(data_dir));
                    let server = crate::McpServer::start_host_isolated(
                        worker_core,
                        media.clone(),
                        media,
                        &project,
                        roots,
                    )?;
                    let cfg = SessionConfig {
                        model: cfg.model,
                        effort: cfg.effort,
                        service_tier: cfg.service_tier,
                        max_turns: Some(cfg.max_turns.unwrap_or(64).min(64)),
                        mcp_url: Some(server.endpoint().into()),
                        tool_names: Some(crate::compact_tool_names()),
                        ..SessionConfig::default()
                    };
                    let mut session = driver
                        .start_session(cfg)
                        .map_err(|e| HostError::Protocol(e.to_string()))?;
                    let events = session.events();
                    let mut observer = HostObserver {
                        state: Arc::clone(&worker_state),
                    };
                    let limits = crate::SessionLimits {
                        max_turns: 64,
                        max_wall_time: Duration::from_mins(30),
                        max_tokens: None,
                    };
                    let mut prompts: Box<dyn Iterator<Item = String>> =
                        if let Some(prompts) = scripted_prompts {
                            Box::new(prompts.into_iter())
                        } else {
                            Box::new(prompts_rx.into_iter())
                        };
                    let (stop, _) = crate::pump_session(
                        session.as_mut(),
                        &events,
                        prompts.as_mut(),
                        Some(&server.confirmations()),
                        crate::ConfirmationPolicy::RejectAndStop,
                        &limits,
                        &worker_counters,
                        &worker_cancel,
                        &mut observer,
                    );
                    drop(session);
                    server.shutdown();
                    Ok(format!("{stop:?}"))
                };
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run));
                let stop = match result {
                    Ok(Ok(stop)) => stop,
                    Ok(Err(e)) => e.to_string(),
                    Err(_) => {
                        "host session panicked; destination and source ownership were unwound"
                            .into()
                    }
                };
                if let Ok(mut state) = worker_state.lock() {
                    state.running = false;
                    state.stop = Some(stop);
                }
            })?;
        self.sessions.insert(
            id,
            HostOwnedSession {
                core,
                branch,
                prompts: Some(prompts_tx),
                cancel,
                counters,
                state,
                thread: Some(thread),
            },
        );
        Ok(id)
    }
    fn session_status(&mut self, id: u64) -> Result<HostSessionStatus, HostError> {
        let branch = self.sessions.get(&id).and_then(|s| s.branch.clone());
        let base = self
            .owner
            .as_ref()
            .and_then(|o| {
                o.durable_sessions()
                    .into_iter()
                    .find(|(_, g)| Some(g.branch_id()) == branch.as_ref())
            })
            .map(|(_, guard)| {
                let bytes = serde_json::to_vec(guard.base())?;
                Ok::<_, HostError>(ObjectRef {
                    record_kind: kinewright_project::bundle_records::RecordKind::SpecialistBase,
                    sha256: kinewright_media::sha256_bytes(&bytes),
                    byte_length: bytes.len() as u64,
                })
            })
            .transpose()?;
        let session = self
            .sessions
            .get_mut(&id)
            .ok_or_else(|| HostRefusal::new("session_missing", "host session is absent"))?;
        let mut state = session.state.lock().map_err(|_| {
            HostRefusal::new("session_failed", "host session status is unavailable")
        })?;
        let events = state.events.drain(..).collect();
        state.bytes = 0;
        let history = session
            .core
            .portable_history()
            .map_err(|e| HostError::Protocol(e.to_string()))?;
        Ok(HostSessionStatus {
            branch,
            base,
            id,
            running: state.running,
            turns: session.counters.snapshot().turns,
            events,
            overflowed: state.overflowed,
            stop: state.stop.clone(),
            history: Some(history),
        })
    }
}

// The real media engine is constructed only on a media operation. Scoped MCP rejects
// unpinned file operations before this boundary; a metadata-only scripted session needs
// neither a GPU nor a NeMo model, just like attachment/proxy.
struct LazyHostMedia {
    data_dir: Option<std::path::PathBuf>,
    engine: OnceLock<Result<Arc<kinewright_media::FfmpegMediaEngine>, kinewright_core::MediaError>>,
}
impl LazyHostMedia {
    fn new(data_dir: Option<std::path::PathBuf>) -> Self {
        Self {
            data_dir,
            engine: OnceLock::new(),
        }
    }
    fn get(
        &self,
    ) -> Result<&Arc<kinewright_media::FfmpegMediaEngine>, kinewright_core::MediaError> {
        self.engine
            .get_or_init(|| {
                let root = self
                    .data_dir
                    .as_ref()
                    .map_or_else(kinewright_media::default_data_dir, |root| Ok(root.clone()))?;
                kinewright_media::FfmpegMediaEngine::new_with_data_dir(root).map(Arc::new)
            })
            .as_ref()
            .map_err(Clone::clone)
    }
}
impl kinewright_core::Playback for LazyHostMedia {
    fn set_document(&self, doc: Arc<Document>) {
        if let Ok(e) = self.get() {
            kinewright_core::Playback::set_document(e.as_ref(), doc);
        }
    }
    fn request_frame(&self, t: kinewright_core::TimeCode) {
        if let Ok(e) = self.get() {
            kinewright_core::Playback::request_frame(e.as_ref(), t);
        }
    }
    fn frames(&self) -> crossbeam_channel::Receiver<kinewright_core::PreviewFrame> {
        self.get().map_or_else(
            |_| crossbeam_channel::never(),
            |e| kinewright_core::Playback::frames(e.as_ref()),
        )
    }
    fn events(&self) -> crossbeam_channel::Receiver<kinewright_core::MediaEvent> {
        self.get().map_or_else(
            |_| crossbeam_channel::never(),
            |e| kinewright_core::Playback::events(e.as_ref()),
        )
    }
    fn play(&self, t: kinewright_core::TimeCode) {
        if let Ok(e) = self.get() {
            kinewright_core::Playback::play(e.as_ref(), t);
        }
    }
    fn pause(&self) {
        if let Ok(e) = self.get() {
            kinewright_core::Playback::pause(e.as_ref());
        }
    }
    fn seek(&self, t: kinewright_core::TimeCode) {
        if let Ok(e) = self.get() {
            kinewright_core::Playback::seek(e.as_ref(), t);
        }
    }
    fn position(&self) -> kinewright_core::TimeCode {
        self.get().map_or(kinewright_core::TimeCode(0), |e| {
            kinewright_core::Playback::position(e.as_ref())
        })
    }
    fn output_peaks(&self) -> [f32; 2] {
        self.get().map_or([0.0; 2], |e| {
            kinewright_core::Playback::output_peaks(e.as_ref())
        })
    }
}
impl kinewright_core::Analysis for LazyHostMedia {
    fn probe(
        &self,
        path: &Path,
    ) -> Result<kinewright_core::MediaAsset, kinewright_core::MediaError> {
        kinewright_core::Analysis::probe(self.get()?.as_ref(), path)
    }

    fn probe_observed(
        &self,
        path: &Path,
        observer: &dyn kinewright_core::ProbeObserver,
    ) -> Result<kinewright_core::MediaAsset, kinewright_core::MediaError> {
        kinewright_core::Analysis::probe_observed(self.get()?.as_ref(), path, observer)
    }
    fn thumbnail_at(
        &self,
        t: kinewright_core::TimeCode,
        max_w: u32,
    ) -> Result<kinewright_core::RgbaImage, kinewright_core::MediaError> {
        kinewright_core::Analysis::thumbnail_at(self.get()?.as_ref(), t, max_w)
    }
    fn request_transcription(&self, asset: kinewright_core::MediaAsset) {
        if let Ok(e) = self.get() {
            kinewright_core::Analysis::request_transcription(e.as_ref(), asset);
        }
    }
    fn transcript_status(
        &self,
        asset: &kinewright_core::MediaAsset,
    ) -> kinewright_core::TranscriptStatus {
        self.get().map_or_else(
            |e| kinewright_core::TranscriptStatus::Failed(e.to_string()),
            |e| kinewright_core::Analysis::transcript_status(e.as_ref(), asset),
        )
    }
    fn timeline_transcript(
        &self,
        document: &Document,
        range: Option<std::ops::Range<kinewright_core::TimeCode>>,
    ) -> Result<Vec<kinewright_core::TimelineTranscriptWord>, kinewright_core::MediaError> {
        kinewright_core::Analysis::timeline_transcript(self.get()?.as_ref(), document, range)
    }
    fn request_silence_detection(&self, asset: kinewright_core::MediaAsset) {
        if let Ok(e) = self.get() {
            kinewright_core::Analysis::request_silence_detection(e.as_ref(), asset);
        }
    }
    fn silence_status(
        &self,
        asset: &kinewright_core::MediaAsset,
    ) -> kinewright_core::SilenceStatus {
        self.get().map_or_else(
            |e| kinewright_core::SilenceStatus::Failed(e.to_string()),
            |e| kinewright_core::Analysis::silence_status(e.as_ref(), asset),
        )
    }
    fn timeline_silences(
        &self,
        document: &Document,
        range: Option<std::ops::Range<kinewright_core::TimeCode>>,
        minimum_source_frames: kinewright_core::TimeCode,
    ) -> Result<Vec<kinewright_core::TimelineSilenceSpan>, kinewright_core::MediaError> {
        kinewright_core::Analysis::timeline_silences(
            self.get()?.as_ref(),
            document,
            range,
            minimum_source_frames,
        )
    }
    fn request_scene_detection(&self, asset: kinewright_core::MediaAsset) {
        if let Ok(e) = self.get() {
            kinewright_core::Analysis::request_scene_detection(e.as_ref(), asset);
        }
    }
    fn scene_status(&self, asset: &kinewright_core::MediaAsset) -> kinewright_core::SceneStatus {
        self.get().map_or_else(
            |e| kinewright_core::SceneStatus::Failed(e.to_string()),
            |e| kinewright_core::Analysis::scene_status(e.as_ref(), asset),
        )
    }
    fn timeline_scene_changes(
        &self,
        document: &Document,
        range: Option<std::ops::Range<kinewright_core::TimeCode>>,
        minimum_confidence_basis_points: u16,
    ) -> Result<Vec<kinewright_core::TimelineSceneChange>, kinewright_core::MediaError> {
        kinewright_core::Analysis::timeline_scene_changes(
            self.get()?.as_ref(),
            document,
            range,
            minimum_confidence_basis_points,
        )
    }
    fn request_thumbnail(
        &self,
        asset: kinewright_core::MediaAsset,
        source_at: kinewright_core::TimeCode,
        max_width: u32,
        request_generation: u64,
    ) -> bool {
        self.get().is_ok_and(|e| {
            kinewright_core::Analysis::request_thumbnail(
                e.as_ref(),
                asset,
                source_at,
                max_width,
                request_generation,
            )
        })
    }
    fn request_waveform(
        &self,
        asset: kinewright_core::MediaAsset,
        request_generation: u64,
    ) -> bool {
        self.get().is_ok_and(|e| {
            kinewright_core::Analysis::request_waveform(e.as_ref(), asset, request_generation)
        })
    }
    fn visual_asset_results(
        &self,
    ) -> crossbeam_channel::Receiver<kinewright_core::VisualAssetResult> {
        self.get().map_or_else(
            |_| crossbeam_channel::never(),
            |e| kinewright_core::Analysis::visual_asset_results(e.as_ref()),
        )
    }
}

// Existing drivers discover credentials by exact in-process endpoint identity, never by
// project/discovery files or URL query tokens. The registry does not launch or own sessions.
fn credentials() -> &'static Mutex<BTreeMap<String, HostBootstrap>> {
    static CREDENTIALS: OnceLock<Mutex<BTreeMap<String, HostBootstrap>>> = OnceLock::new();
    CREDENTIALS.get_or_init(|| Mutex::new(BTreeMap::new()))
}
pub(crate) fn register_mcp(endpoint: &str, bootstrap: HostBootstrap) {
    if let Ok(mut credentials) = credentials().lock() {
        credentials.insert(endpoint.into(), bootstrap);
    }
}
pub(crate) fn unregister_mcp(endpoint: &str) {
    if let Ok(mut credentials) = credentials().lock() {
        credentials.remove(endpoint);
    }
}
pub(crate) fn mcp_credentials(endpoint: &str) -> Option<HostBootstrap> {
    credentials().lock().ok()?.get(endpoint).cloned()
}
pub(crate) fn mcp_headers(
    bootstrap: &HostBootstrap,
) -> Result<reqwest::header::HeaderMap, HostError> {
    let mut headers = reqwest::header::HeaderMap::new();
    for (key, value) in [
        ("authorization", bootstrap.auth.bearer()),
        ("x-kinewright-project", bootstrap.endpoint.project.clone()),
        ("x-kinewright-protocol", HOST_PROTOCOL.to_string()),
        ("x-kinewright-roots", bootstrap.roots.wire_header()?),
    ] {
        headers.insert(
            reqwest::header::HeaderName::from_static(key),
            reqwest::header::HeaderValue::from_str(&value)
                .map_err(|_| HostError::Protocol("invalid attachment header".into()))?,
        );
    }
    Ok(headers)
}
/// Middleware executes before MCP initialization/list/read/call, including GET and DELETE.
/// C5 fix 7: requests that reached a task MCP endpoint in this process, and
/// those that passed its header and root checks. An MCP client's first
/// request is `initialize`, so an admitted request means the CLI's handshake
/// reached Kinewright's loopback endpoint. The dry launch reads both.
#[cfg(any(test, feature = "test-util"))]
pub(crate) static TASK_MCP_REQUESTS: [std::sync::atomic::AtomicU64; 2] =
    [const { std::sync::atomic::AtomicU64::new(0) }; 2];
pub(crate) async fn guard_mcp(
    State(bootstrap): State<HostBootstrap>,
    request: Request,
    next: axum::middleware::Next,
) -> Response {
    #[cfg(any(test, feature = "test-util"))]
    TASK_MCP_REQUESTS[0].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    if let Err(status) = check_headers(request.headers(), &bootstrap) {
        return status.into_response();
    }
    let roots = request
        .headers()
        .get("x-kinewright-roots")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| serde_json::from_str::<SessionRoots>(v).ok());
    if roots.and_then(|r| r.canonicalize().ok()).is_none() {
        return StatusCode::FORBIDDEN.into_response();
    }
    #[cfg(any(test, feature = "test-util"))]
    TASK_MCP_REQUESTS[1].fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    next.run(request).await
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bootstrap_replacement_releases_the_placeholder_lease_synchronously() {
        let temp = kinewright_media::test_support::TempDirectory::new_in(
            &kinewright_media::test_support::workspace_target_dir(),
            "bootstrap-history-lease",
        );
        let mut owner = HostCommandOwner::open(HostConfig {
            data_dir: Some(temp.path("data")),
            desktop_notifications: false,
            scheduler_settings: Some(temp.path("scheduler")),
            project: "bootstrap-history-lease".into(),
            path: None,
            roots: SessionRoots::default(),
            origin: HostOrigin::Headless,
        })
        .unwrap();
        let placeholder = owner.core().clone();
        let selected = Core::for_test(Document::default()).unwrap();
        owner
            .install(HostSnapshot::capture(&selected).unwrap())
            .unwrap();
        assert_eq!(
            owner
                .core()
                .history_pool()
                .lease_counts(kinewright_project::operation_history::Role::Ordinary)
                .unwrap()
                .0,
            1,
            "BOOTSTRAP_REPLACEMENT_HAS_ONE_LIVE_LEASE"
        );
        assert_eq!(
            placeholder.attachment_state().unwrap(),
            AttachmentState::Sealed,
            "BOOTSTRAP_PLACEHOLDER_IS_RETIRED_WITH_ESCAPED_HANDLES"
        );
        assert_eq!(
            owner.core().snapshot_identity().unwrap(),
            selected.snapshot_identity().unwrap()
        );
    }
    /// C5 fix 5: a direct adapter whose provider writes a credential-looking
    /// value to stderr and exits 1 reports a fixed message. The value reaches
    /// neither the error event nor the host's retained session state.
    #[test]
    fn s4b_c5_fix5_adapter_stderr_reaches_no_event_or_host_state() {
        use crate::provider_stderr::witness::{ADAPTER_STDERR_SECRET, adapter_stderr_witness};
        let secret = ADAPTER_STDERR_SECRET.split_once('=').unwrap().1;
        let outputs = adapter_stderr_witness();
        assert_eq!(outputs.len(), 3, "C5_FIX5_ADAPTERS");
        for (adapter, events) in outputs {
            let errors = events
                .iter()
                .filter_map(|event| match event {
                    AgentEvent::Error(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert!(!errors.is_empty(), "C5_FIX5_NO_ERROR {adapter} {events:?}");
            for event in &events {
                assert!(
                    !format!("{event:?}").contains(secret),
                    "C5_FIX5_STDERR_IN_EVENT {adapter} {event:?}"
                );
            }
            let expected = |text: &str| match adapter {
                // The Codex reader may kill a child that closed stdout but
                // is not yet reaped; then the status is a signal.
                "codex" => {
                    text == "Codex exited with status 1 before replying"
                        || text.starts_with("Codex stopped before replying (")
                }
                "copilot" => text == "Copilot exited with status 1 before replying",
                _ => text.ends_with("Fixture ACP agent closed its ACP stream"),
            };
            assert!(
                errors.iter().all(|text| expected(text)),
                "C5_FIX5_MESSAGE {adapter} {errors:?}"
            );
            let state = Arc::new(Mutex::new(SessionState {
                events: VecDeque::new(),
                bytes: 0,
                overflowed: false,
                running: true,
                stop: None,
            }));
            let mut observer = HostObserver {
                state: Arc::clone(&state),
            };
            for event in &events {
                let _ = crate::SessionObserver::on_event(&mut observer, event);
            }
            let retained = state.lock().unwrap();
            assert!(
                retained.events.iter().any(|event| event.kind == "error"),
                "C5_FIX5_HOST_KEPT_NO_ERROR {adapter}"
            );
            for event in &retained.events {
                assert!(
                    !event.text.contains(secret),
                    "C5_FIX5_STDERR_IN_HOST_STATE {adapter} {}",
                    event.text
                );
            }
            eprintln!("C5_FIX5_ADAPTER {adapter} errors={errors:?}");
        }
    }
    #[test]
    fn s3_portable_roles_revoke_and_refuse_before_manual_write_admission() {
        let configuration = || HostConfig {
            data_dir: Some(
                (std::env::temp_dir().join(format!(
                    "fixture-scheduler-{}",
                    kinewright_media::sha256_bytes(
                        HostAuth::generate().unwrap().bearer().as_bytes()
                    )
                )))
                .with_extension("voice-data"),
            ),
            desktop_notifications: false,
            scheduler_settings: Some(std::env::temp_dir().join(format!(
                "fixture-scheduler-{}",
                kinewright_media::sha256_bytes(HostAuth::generate().unwrap().bearer().as_bytes())
            ))),
            project: "portable-s3-roles".into(),
            path: None,
            roots: SessionRoots::default(),
            origin: HostOrigin::Headless,
        };
        let host = WriterHost::start(configuration()).unwrap();
        let viewer = host
            .attach(
                "person-viewer".into(),
                AttachmentRole::Viewer,
                SessionRoots::default(),
            )
            .unwrap();
        let old = viewer.bootstrap();
        let producer = host
            .attach(
                "snapshot-producer".into(),
                AttachmentRole::Producer,
                SessionRoots::default(),
            )
            .unwrap();
        let before = host
            .client()
            .request(HostCommand::ReadHistory)
            .unwrap()
            .history;
        for client in [&viewer, &producer] {
            let reply = client
                .request(HostCommand::AcquireManual {
                    client: "x".repeat(64),
                })
                .unwrap();
            assert_eq!(reply.error.unwrap().code, "role_refused");
            assert_eq!(
                host.client()
                    .request(HostCommand::ReadHistory)
                    .unwrap()
                    .history,
                before
            );
        }
        assert_eq!(
            viewer
                .request(HostCommand::Shutdown)
                .unwrap()
                .error
                .unwrap()
                .code,
            "role_refused"
        );
        assert!(viewer.request(HostCommand::Detach).unwrap().error.is_none());
        assert!(viewer.request(HostCommand::Status).is_err());
        host.shutdown().unwrap();
        let replacement = WriterHost::start(configuration()).unwrap();
        let stale =
            HostClient::connect(replacement.endpoint().clone(), old.auth, old.roots).unwrap();
        assert!(stale.request(HostCommand::Status).is_err());
        let fresh = replacement
            .attach(
                "person-viewer".into(),
                AttachmentRole::Viewer,
                SessionRoots::default(),
            )
            .unwrap();
        assert!(fresh.request(HostCommand::Status).unwrap().error.is_none());
        assert_eq!(
            fresh
                .request(HostCommand::Shutdown)
                .unwrap()
                .error
                .unwrap()
                .code,
            "role_refused"
        );
        replacement.shutdown().unwrap();
    }

    #[test]
    fn protocol_refusals_preserve_native_error_and_do_not_disclose_credentials() {
        let error = HostRefusal::from(BundleError::Io(std::io::Error::from_raw_os_error(13)));
        assert_eq!(error.code, "io");
        assert_eq!(error.native_code, Some(13));
        let auth = HostAuth::generate().unwrap();
        let bootstrap = HostBootstrap {
            endpoint: HostEndpoint {
                address: "127.0.0.1:1".parse().unwrap(),
                project: "test".into(),
                protocol: HOST_PROTOCOL,
            },
            auth,
            roots: SessionRoots::default(),
        };
        let discovery = serde_json::to_string(&bootstrap.endpoint).unwrap();
        assert!(!discovery.contains("auth"));
        assert!(!format!("{bootstrap:?}").contains(&bootstrap.auth.bearer()));
    }
    #[test]
    fn ordinary_attachment_and_history_use_real_authenticated_loopback() {
        let host = WriterHost::start(HostConfig {
            data_dir: Some(
                (std::env::temp_dir().join(format!(
                    "fixture-scheduler-{}",
                    kinewright_media::sha256_bytes(
                        HostAuth::generate().unwrap().bearer().as_bytes()
                    )
                )))
                .with_extension("voice-data"),
            ),
            desktop_notifications: false,
            scheduler_settings: Some(std::env::temp_dir().join(format!(
                "fixture-scheduler-{}",
                kinewright_media::sha256_bytes(HostAuth::generate().unwrap().bearer().as_bytes())
            ))),
            project: "unit-host".into(),
            path: None,
            roots: SessionRoots::default(),
            origin: HostOrigin::Headless,
        })
        .unwrap();
        let client = host.client();
        assert!(client.request(HostCommand::Attach).unwrap().error.is_none());
        let history = client
            .request(HostCommand::ReadHistory)
            .unwrap()
            .history
            .unwrap();
        assert!(
            history
                .validate(&kinewright_project::operation_history::HistoryPool::new(
                    kinewright_project::operation_history::PoolLimits::default()
                ))
                .unwrap()
                .into_reader()
                .unwrap()
                .history()
                .undo()
                .is_empty()
        );
        let bad = HostClient::connect(
            client.endpoint().clone(),
            HostAuth::generate().unwrap(),
            SessionRoots::default(),
        )
        .unwrap();
        assert!(bad.request(HostCommand::ReadHistory).is_err());
        host.shutdown().unwrap();
    }
    #[test]
    fn fu3_bootstrap_checks_snapshot_before_retention_and_installs_exact_history() {
        use kinewright_core::{Command, Event, Operation, Track, TrackId, TrackKind};
        let core = Core::for_test(Document::default()).unwrap();
        assert!(matches!(
            core.request(Command::Do(Operation::AddTrack {
                track: Track {
                    id: TrackId(1),
                    kind: TrackKind::Video,
                    name: None,
                    sync_lock: true,
                    clips: vec![],
                },
            }))
            .unwrap(),
            Event::DocumentChanged { .. }
        ));
        let expected = core.portable_history().unwrap();
        for corrupt in [true, false] {
            let proved = Arc::new(AtomicBool::new(false));
            let called = Arc::clone(&proved);
            let source = SourceServer::start_context(move || {
                called.store(true, Ordering::Release);
                Ok(())
            })
            .unwrap();
            let mut snapshot = HostSnapshot::from_history(expected.clone()).unwrap();
            if corrupt {
                snapshot.history_sha256 = "0".repeat(64);
            }
            let result = HostCommandOwner::open(HostConfig {
                data_dir: Some(
                    (std::env::temp_dir().join(format!(
                        "fixture-scheduler-{}",
                        kinewright_media::sha256_bytes(
                            HostAuth::generate().unwrap().bearer().as_bytes()
                        )
                    )))
                    .with_extension("voice-data"),
                ),
                desktop_notifications: false,
                scheduler_settings: Some(std::env::temp_dir().join(format!(
                    "fixture-scheduler-{}",
                    kinewright_media::sha256_bytes(
                        HostAuth::generate().unwrap().bearer().as_bytes()
                    )
                ))),
                project: "fu3-bootstrap".into(),
                path: None,
                roots: SessionRoots::default(),
                origin: HostOrigin::Gui {
                    retention: HostSourceBinding {
                        source: None,
                        inputs: None,
                        callback: source.bootstrap(),
                    },
                    initial_snapshot: Some(snapshot),
                    expected_root_sha256: None,
                    expected_project_id: None,
                },
            });
            if corrupt {
                let Err(HostError::Refused(error)) = result else {
                    panic!("corrupt bootstrap snapshot must be refused");
                };
                assert_eq!(error.code, "history_changed");
                assert!(!proved.load(Ordering::Acquire));
            } else {
                let mut owner = result.unwrap();
                assert!(proved.load(Ordering::Acquire));
                assert_eq!(owner.core().portable_history().unwrap(), expected);
                let empty = Core::for_test(Document::default()).unwrap();
                let mut invalid = HostSnapshot::capture(&empty).unwrap();
                invalid.history_sha256 = "0".repeat(64);
                let reply = owner.execute(
                    HostCommand::Save { snapshot: invalid },
                    SessionRoots::default(),
                );
                assert_eq!(reply.error.unwrap().code, "history_changed");
                assert_eq!(owner.core().portable_history().unwrap(), expected);
            }
        }
    }
    #[test]
    fn snapshot_digest_refusal_precedes_any_owner_install() {
        let core = Core::for_test(Document::default()).unwrap();
        let mut snapshot = HostSnapshot::capture(&core).unwrap();
        snapshot.history_sha256 = "0".repeat(64);
        let mut owner = HostCommandOwner::open(HostConfig {
            data_dir: Some(
                (std::env::temp_dir().join(format!(
                    "fixture-scheduler-{}",
                    kinewright_media::sha256_bytes(
                        HostAuth::generate().unwrap().bearer().as_bytes()
                    )
                )))
                .with_extension("voice-data"),
            ),
            desktop_notifications: false,
            scheduler_settings: Some(std::env::temp_dir().join(format!(
                "fixture-scheduler-{}",
                kinewright_media::sha256_bytes(HostAuth::generate().unwrap().bearer().as_bytes())
            ))),
            project: "unit-snapshot".into(),
            path: None,
            roots: SessionRoots::default(),
            origin: HostOrigin::Headless,
        })
        .unwrap();
        let reply = owner.execute(HostCommand::Save { snapshot }, SessionRoots::default());
        assert_eq!(reply.error.unwrap().code, "history_changed");
        assert!(
            owner
                .core()
                .export_history()
                .unwrap()
                .history()
                .undo
                .is_empty()
        );
    }
}

#[cfg(all(test, target_os = "linux"))]
mod c12_tests;
#[cfg(test)]
mod ja_s3_host;
#[cfg(all(test, target_os = "linux"))]
mod s2h_tests;

#[cfg(all(test, target_os = "linux"))]
pub(super) fn wait_runtime_recovery(host: &WriterHost) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    loop {
        host.runtime.update();
        let status = host
            .client()
            .request(HostCommand::Status)
            .unwrap()
            .status
            .native_runtime_status;
        if status.is_none() {
            return;
        }
        if status
            .as_deref()
            .is_some_and(|s| !s.contains("checking native recovery"))
        {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "C4_RECOVERY_FINISH {status:?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[cfg(all(target_os = "linux", feature = "eval-harness"))]
mod codex_witness;
#[cfg(all(target_os = "linux", feature = "eval-harness"))]
#[doc(hidden)]
pub use codex_witness::{
    run_installed_claude_director_witness, run_installed_claude_dry_launch,
    run_installed_codex_director_witness, run_installed_codex_dry_launch,
    run_installed_codex_local_policy_witness, run_installed_codex_network_witness,
    run_unpaid_policy_witness,
};

#[cfg(all(target_os = "linux", any(test, feature = "test-util")))]
mod qualification_gate;

#[cfg(all(feature = "te1-eval", target_os = "linux"))]
pub(crate) mod te1_eval;

#[cfg(feature = "te1-eval")]
pub(crate) mod te1_eval_surface;

/// Recovery instructions shared by the host and Studio.
pub mod task_preparation_words;

pub use task_mcp::consent::EditApproval;

#[cfg(all(test, target_os = "linux"))]
fn document_for_test(core: &Core) -> Arc<Document> {
    let kinewright_core::Event::QueryResult(kinewright_core::QueryResult::Document(document)) =
        core.request(kinewright_core::Command::Query(
            kinewright_core::Query::Document,
        ))
        .unwrap()
    else {
        panic!("document query")
    };
    document
}

#[cfg(all(test, target_os = "linux"))]
fn received_reply_for_test(reply: HostReply) -> HostReply {
    let bytes = serde_json::to_vec(&reply).unwrap();
    drop(reply);
    serde_json::from_slice(&bytes).unwrap()
}
#[cfg(all(test, target_os = "linux"))]
fn received_snapshot_for_test(core: &Core) -> Result<HostSnapshot, HostError> {
    // These fixtures stand in for a separate GUI process. Its sender lease
    // must not become an extra history holder inside the writer's pool.
    let capture = HostSnapshot::capture(core)?;
    let bytes = serde_json::to_vec(&capture)?;
    drop(capture);
    Ok(serde_json::from_slice(&bytes)?)
}
#[cfg(all(test, target_os = "linux"))]
fn host_snapshot_for_test(host: &WriterHost) -> HostSnapshot {
    let owner = host.owner.upgrade().unwrap();
    locked_host_snapshot_for_test(&owner)
}
#[cfg(all(test, target_os = "linux"))]
fn locked_host_snapshot_for_test(owner: &std::sync::Mutex<HostCommandOwner>) -> HostSnapshot {
    let owner = owner.lock().unwrap();
    received_snapshot_for_test(owner.core()).unwrap()
}

#[cfg(test)]
#[path = "history_door_audit_tests.rs"]
mod history_door_audit_tests;
