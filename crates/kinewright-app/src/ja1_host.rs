//! GUI client state for the shipping writer host. Source ownership stays in the GUI.
use super::{Action, RECOVERY_REOPEN_TEXT, RETENTION_LOST_TEXT};
use eframe::egui;
use kinewright_agent::writer_host::{
    HostChoiceKind, HostClient, HostCommand, HostConfig, HostError, HostOrigin, HostReply,
    HostSnapshot, HostSourceBinding, HostStatus, SessionRoots, SourceServer,
};
use kinewright_project::operation_actor::AcceptedCut;
use kinewright_project::operation_protocol::EncodedMessage;
use kinewright_project::{
    bundle::BundleError, bundle_records::ObjectRef, editing_session::Ja1EditingSession,
    source_boundary::BorrowedSourceDescriptor,
};
use std::{
    path::{Path, PathBuf},
    process::Child,
    thread::JoinHandle,
    time::{Duration, Instant},
};

#[path = "ja1_host_recovery.rs"]
mod recovery;
#[cfg(all(test, target_os = "linux"))]
#[path = "ja1_host_transport_tests.rs"]
pub(super) mod transport_tests;

#[cfg(test)]
thread_local! {
    /// The scheduler settings folder hosts launched on this test thread read.
    pub(crate) static SCHEDULER_SETTINGS: std::cell::RefCell<Option<PathBuf>> =
        const { std::cell::RefCell::new(None) };
    static DEFAULT_TEST_SCHEDULER: kinewright_media::test_support::TempDirectory =
        kinewright_media::test_support::TempDirectory::new_in(&kinewright_media::test_support::workspace_target_dir(), "app-test-scheduler");
}
#[cfg(test)]
pub(crate) fn test_scheduler_folder() -> PathBuf {
    SCHEDULER_SETTINGS
        .with(|folder| folder.borrow().clone())
        .unwrap_or_else(|| DEFAULT_TEST_SCHEDULER.with(|folder| folder.root().into()))
}

#[cfg(test)]
pub(crate) fn test_data_dir() -> PathBuf {
    std::env::var_os("KINEWRIGHT_STUDIO_VOICE_MODEL_DATA_DIR")
        .map_or_else(|| test_scheduler_folder().join("voice-data"), PathBuf::from)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SwitchState {
    Complete,
    Pending,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RecoveryPause {
    None,
    ReopenRequired,
}

#[cfg_attr(
    all(test, target_os = "linux"),
    allow(
        clippy::struct_excessive_bools,
        reason = "The fourth flag is a test-only publication gate; production state is unchanged"
    )
)]
pub(super) struct HostAttachment {
    issuer: Option<kinewright_agent::writer_host::HostIssuer>,
    hook_inflight: Option<JoinHandle<Result<HostReply, kinewright_agent::writer_host::HostError>>>,
    hook_reply: Option<HostReply>,
    continuation_detached: bool,
    shutdown_accepted: bool,
    installed_switch: Option<(
        kinewright_project::bundle_switch::SwitchAttachment,
        super::PreparedView,
    )>,
    pub(super) switch_envelope: Option<kinewright_project::receipts::CommandEnvelope>,
    prepared_switch: Option<(
        kinewright_project::editing_session::PreparedGuiSwitch,
        super::PreparedView,
    )>,
    pub(super) unknown_operation: bool,
    switch_state: SwitchState,
    next_operation: u64,
    pending_operation: Option<(u64, HostCommand)>,
    pending_voice: Option<kinewright_core::MediaSourceFingerprint>,
    executable: PathBuf,
    context: std::sync::Weak<std::sync::atomic::AtomicBool>,
    recovery: Option<JoinHandle<Result<recovery::RecoveredManual, BundleError>>>,
    recovery_pause: RecoveryPause,
    recovery_plan: std::sync::Arc<std::sync::Mutex<Option<recovery::RecoveryPlan>>>,
    recovery_originals: Vec<kinewright_project::operation_protocol::EncodedMessage>,
    pub client: HostClient,
    pub status: HostStatus,
    source: Option<BorrowedSourceDescriptor>,
    inputs: ObjectRef,
    // Callback execution borrows the real GUI admission; it has no source Close callback.
    source_server: Option<SourceServer>,
    pending_source_server: Option<SourceServer>,
    pending_imported_media: Option<kinewright_core::AssetId>,
    child: Option<Child>,
    pub cut: Option<AcceptedCut>,
    heartbeat: Option<StatusLane>,
    last_heartbeat: Instant,
    /// JA-1 S6 C4: a desktop notification click the host reported and this
    /// view has not acted on yet; the host repeats it until acknowledged.
    notification_select: Option<kinewright_agent::writer_host::NotificationSelect>,
    /// The newest click nonce taken, so a repeated status selects once.
    last_select_nonce: u64,
    pub manual: Option<super::ManualProducerGate>,
    // UI commands and notices outlive a replaceable manual lease during recovery.
    pub(super) edits: crate::manual_edits::ManualEdits,
    manual_client: String,
    #[cfg(all(test, target_os = "linux"))]
    pub(super) manual_publication_hold: bool,
    #[cfg(all(test, target_os = "linux"))]
    pub(super) after_first_manual_reply: Option<Box<dyn FnOnce() + Send>>,
    manual_inflight:
        Option<JoinHandle<Result<HostReply, kinewright_agent::writer_host::HostError>>>,
}

type StatusLane = JoinHandle<Result<HostReply, kinewright_agent::writer_host::HostError>>;

impl HostAttachment {
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn set_fixture_issuer(&mut self, issuer: kinewright_agent::writer_host::HostIssuer) {
        self.issuer = Some(issuer);
    }
    fn owner_document(
        owner: &Ja1EditingSession,
    ) -> Result<std::sync::Arc<kinewright_core::Document>, BundleError> {
        match owner
            .core()
            .request(kinewright_core::Command::Query(
                kinewright_core::Query::Document,
            ))
            .map_err(|error| BundleError::Corrupt(error.to_string()))?
        {
            kinewright_core::Event::QueryResult(kinewright_core::QueryResult::Document(
                document,
            )) => Ok(document),
            _ => Err(BundleError::HistoryChanged),
        }
    }
    pub fn import_unsaved_media(
        &mut self,
        owner: &mut Ja1EditingSession,
        path: &Path,
    ) -> Result<(kinewright_core::AssetId, HostReply), BundleError> {
        if self.unknown_operation || self.pending_source_server.is_some() || self.recovery.is_some()
        {
            return Err(BundleError::Unsettled);
        }
        let (asset, _) = owner.import_owned_media(path)?;
        let transfer = owner.refresh_unsaved_host_source()?;
        self.cut = Some(owner.recapture_host_recovery_cut()?);
        self.source = transfer.source;
        self.inputs = transfer.inputs;
        self.pending_imported_media = Some(asset.id);
        self.unknown_operation = true;
        let reply = self.resume_unsaved_import(owner)?;
        Ok((asset.id, reply))
    }

    pub fn unsaved_import_pending(&self) -> bool {
        self.pending_imported_media.is_some()
    }

    fn resume_unsaved_import(
        &mut self,
        owner: &Ja1EditingSession,
    ) -> Result<HostReply, BundleError> {
        let source = self.source.as_ref().ok_or(BundleError::HistoryChanged)?;
        let service = owner
            .source()
            .ok_or(BundleError::HistoryChanged)?
            .borrowed_source_service(source)?;
        let server = SourceServer::start(service).map_err(host_error)?;
        let binding = HostSourceBinding {
            source: Some(source.clone()),
            inputs: Some(self.inputs.clone()),
            callback: server.bootstrap(),
        };
        self.pending_source_server = Some(server);
        let snapshot = HostSnapshot::capture(owner.core()).map_err(host_error)?;
        let reply =
            self.foreground_request(HostCommand::RefreshUnsavedInputs { binding, snapshot })?;
        if reply.error.is_none() {
            self.pending_operation = None;
            self.unknown_operation = false;
        }
        Ok(reply)
    }

    pub fn accept_unsaved_inputs(
        &mut self,
    ) -> Result<Option<kinewright_core::AssetId>, BundleError> {
        let server = self
            .pending_source_server
            .take()
            .ok_or(BundleError::HistoryChanged)?;
        self.source_server = Some(server);
        Ok(self.pending_imported_media.take())
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn prepared_switch_probe(
        &self,
    ) -> Option<kinewright_project::operation_actor::Core> {
        self.prepared_switch
            .as_ref()
            .map(|(actor, _)| actor.core().clone())
    }
    pub fn restore_switch(
        &mut self,
        owner: &mut Ja1EditingSession,
        committed: &kinewright_project::bundle_switch::SwitchAttachment,
    ) -> Result<(HostReply, super::PreparedView), BundleError> {
        drop(committed.verify(owner.core().history_pool())?);
        if let Some((installed, _)) = &self.installed_switch
            && installed.identity()? != committed.identity()?
        {
            return Err(BundleError::HistoryChanged);
        }
        if self.installed_switch.is_none() {
            let cut = self.cut.as_ref().ok_or(BundleError::HistoryChanged)?;
            let mut prepared = None;
            if self
                .prepared_switch
                .as_ref()
                .is_some_and(|(actor, _)| !actor.matches(committed))
            {
                self.prepared_switch = None;
            }
            if let Some((actor, view)) = self.prepared_switch.take() {
                owner.activate_prepared_gui_switch(cut, committed, actor)?;
                prepared = Some(view);
            } else {
                owner.activate_host_switch(cut, committed, |core| {
                    prepared = Some(super::PreparedView::prepare(core)?);
                    Ok(())
                })?;
            }
            self.cut = Some(owner.recapture_host_recovery_cut()?);
            self.installed_switch = Some((
                committed.clone(),
                prepared.ok_or(BundleError::HistoryChanged)?,
            ));
        }
        // The fresh GUI actor remains Frozen while the host checks the current pointer.
        let reply = self
            .client
            .request(HostCommand::ConfirmSwitch {
                client: self.manual_client.clone(),
                installed: Box::new(committed.identity()?),
            })
            .map_err(host_error)?;
        if let Some(error) = &reply.error {
            return Err(BundleError::Identity(error.to_string()));
        }
        let permit = owner.finish_host_switch(
            reply
                .manual_lease
                .clone()
                .ok_or(BundleError::HistoryChanged)?,
            reply
                .manual_inputs
                .clone()
                .ok_or(BundleError::HistoryChanged)?,
            self.context.upgrade().ok_or(BundleError::HistoryChanged)?,
        )?;
        self.inputs = committed.current.inputs.clone();
        self.manual = Some(super::ManualProducerGate {
            actor: owner.core().actor_identity(),
            permit,
        });
        self.client = self.client.with_manual_editor(self.manual_client.clone());
        self.cut = None;
        let (_, view) = self
            .installed_switch
            .take()
            .ok_or(BundleError::HistoryChanged)?;
        Ok((reply, view))
    }
    pub(super) fn complete_switch_handoff(&mut self) {
        self.switch_envelope = None;
        self.switch_state = SwitchState::Complete;
        self.pending_operation = None;
        self.unknown_operation = false;
    }
    #[allow(
        clippy::too_many_lines,
        reason = "one bootstrap transaction owns writer release, child acquisition and verified rollback"
    )]
    pub fn launch(
        owner: &mut Ja1EditingSession,
        executable: &Path,
        project: String,
        roots: SessionRoots,
        context: std::sync::Weak<std::sync::atomic::AtomicBool>,
    ) -> Result<Self, BundleError> {
        let manual_client = serde_json::to_value(
            kinewright_agent::writer_host::HostAuth::generate().map_err(host_error)?,
        )
        .map_err(|error| BundleError::Corrupt(error.to_string()))?
        .as_str()
        .ok_or(BundleError::HistoryChanged)?
        .to_owned();
        let transfer = owner.prepare_host_attachment()?;
        let launch_path = transfer.named_path.clone();
        let launch_root = transfer.expected_root_sha256.clone();
        let retained_context = context.clone();
        let source_server = Some(
            if let Some(reader) = transfer.source_service {
                SourceServer::start(reader)
            } else {
                SourceServer::start_context(move || {
                    if context
                        .upgrade()
                        .is_some_and(|live| live.load(std::sync::atomic::Ordering::Acquire))
                    {
                        Ok(())
                    } else {
                        Err(BundleError::Identity(
                            "the originating GUI context is closed".into(),
                        ))
                    }
                })
            }
            .map_err(|error| {
                Self::failed_launch(
                    owner,
                    launch_path.as_deref(),
                    launch_root.as_deref(),
                    host_error(error),
                )
            })?,
        );
        let retention = HostSourceBinding {
            source: transfer.source.clone(),
            inputs: transfer.source.as_ref().map(|_| transfer.inputs.clone()),
            callback: source_server
                .as_ref()
                .expect("GUI source service")
                .bootstrap(),
        };
        #[cfg(test)]
        let data_dir = test_data_dir();
        #[cfg(not(test))]
        let data_dir = person_data_dir().map_err(|error| {
            Self::failed_launch(owner, launch_path.as_deref(), launch_root.as_deref(), error)
        })?;
        let launched = HostClient::launch_with_issuer(
            executable,
            HostConfig {
                data_dir: Some(data_dir),
                // Production hosts read the person's scheduler settings folder.
                #[cfg(test)]
                scheduler_settings: Some(test_scheduler_folder()),
                #[cfg(not(test))]
                scheduler_settings: None,
                // JA-1 S6 C4: the app notifies on every seal; its tests never do.
                desktop_notifications: cfg!(not(test)),
                project,
                path: transfer.named_path,
                roots,
                origin: HostOrigin::Gui {
                    retention,
                    initial_snapshot: Some(HostSnapshot::from_history(transfer.history).map_err(
                        |error| {
                            Self::failed_launch(
                                owner,
                                launch_path.as_deref(),
                                launch_root.as_deref(),
                                host_error(error),
                            )
                        },
                    )?),
                    expected_root_sha256: transfer.expected_root_sha256,
                    expected_project_id: transfer.project_id,
                },
            },
        );
        let (client, mut child, issuer) = match launched {
            Ok(launched) => launched,
            Err(error) => {
                if let Err(cause) =
                    owner.restore_failed_host_launch(launch_path.as_deref(), launch_root.as_deref())
                {
                    owner.host_lost()?;
                    return Err(cause);
                }
                return Err(host_error(error));
            }
        };
        #[cfg(all(test, target_os = "linux"))]
        let client = transport_tests::intercept_launch(client, &manual_client);
        let response = client.request(HostCommand::Attach);
        let unknown = response.is_err() && child.try_wait().map_err(BundleError::Io)?.is_none();
        let attached = response.map_err(host_error).and_then(|reply| {
            if let Some(error) = reply.error {
                return Err(BundleError::Identity(error.to_string()));
            }
            if !reply.status.retention_proven {
                return Err(BundleError::Identity(RETENTION_LOST_TEXT.into()));
            }
            Ok(reply.status)
        });
        let status = match attached {
            Ok(status) => status,
            Err(_) if unknown => HostStatus {
                frozen: true,
                admitted_roots: client.bootstrap().roots,
                message: "The host attachment reply was not confirmed. Retry while this context stays read-only.".into(),
                ..HostStatus::default()
            },
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                owner.host_lost()?;
                return Err(error);
            }
        };
        let cut = if unknown {
            Some(owner.recapture_host_recovery_cut()?)
        } else {
            None
        };
        Ok(Self {
            issuer: Some(issuer),
            hook_inflight: None,
            hook_reply: None,
            continuation_detached: false,
            shutdown_accepted: false,
            unknown_operation: unknown,
            switch_state: SwitchState::Complete,
            next_operation: if unknown { 2 } else { 1 },
            pending_voice: None,
            pending_operation: unknown.then_some((1, HostCommand::Attach)),
            installed_switch: None,
            prepared_switch: None,
            switch_envelope: None,
            executable: executable.to_path_buf(),
            context: retained_context,
            recovery: None,
            recovery_pause: RecoveryPause::None,
            recovery_plan: std::sync::Arc::default(),
            recovery_originals: vec![],
            client: client.with_manual_editor(manual_client.clone()),
            status,
            source: transfer.source,
            inputs: transfer.inputs,
            source_server,
            pending_source_server: None,
            pending_imported_media: None,
            child: Some(child),
            cut,
            heartbeat: None,
            last_heartbeat: Instant::now(),
            notification_select: None,
            last_select_nonce: 0,
            manual: None,
            manual_client,
            #[cfg(all(test, target_os = "linux"))]
            manual_publication_hold: false,
            #[cfg(all(test, target_os = "linux"))]
            after_first_manual_reply: None,
            manual_inflight: None,
            edits: crate::manual_edits::ManualEdits::default(),
        })
    }

    fn failed_launch(
        owner: &mut Ja1EditingSession,
        path: Option<&Path>,
        root: Option<&str>,
        error: BundleError,
    ) -> BundleError {
        match owner.restore_failed_host_launch(path, root) {
            Ok(()) => error,
            Err(cause) => {
                let _ = owner.host_lost();
                cause
            }
        }
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn connected(
        client: HostClient,
        source: Option<BorrowedSourceDescriptor>,
        inputs: ObjectRef,
        source_server: SourceServer,
        context: std::sync::Weak<std::sync::atomic::AtomicBool>,
    ) -> Result<Self, BundleError> {
        let reply = client.request(HostCommand::Attach).map_err(host_error)?;
        if let Some(error) = reply.error {
            return Err(BundleError::Identity(error.to_string()));
        }
        if !reply.status.retention_proven {
            return Err(BundleError::Identity(RETENTION_LOST_TEXT.into()));
        }
        Ok(Self {
            unknown_operation: false,
            issuer: None,
            hook_inflight: None,
            hook_reply: None,
            continuation_detached: false,
            shutdown_accepted: false,
            switch_state: SwitchState::Complete,
            next_operation: 1,
            pending_voice: None,
            pending_operation: None,
            installed_switch: None,
            prepared_switch: None,
            switch_envelope: None,
            executable: PathBuf::new(),
            context,
            recovery: None,
            recovery_pause: RecoveryPause::None,
            recovery_plan: std::sync::Arc::default(),
            recovery_originals: vec![],
            client,
            status: reply.status,
            source,
            inputs,
            source_server: Some(source_server),
            pending_source_server: None,
            pending_imported_media: None,
            child: None,
            cut: None,
            heartbeat: None,
            last_heartbeat: Instant::now(),
            notification_select: None,
            last_select_nonce: 0,
            manual: None,
            manual_client: serde_json::to_value(
                kinewright_agent::writer_host::HostAuth::generate().map_err(host_error)?,
            )
            .map_err(|e| BundleError::Corrupt(e.to_string()))?
            .as_str()
            .ok_or(BundleError::HistoryChanged)?
            .to_owned(),
            #[cfg(all(test, target_os = "linux"))]
            manual_publication_hold: false,
            #[cfg(all(test, target_os = "linux"))]
            after_first_manual_reply: None,
            manual_inflight: None,
            edits: crate::manual_edits::ManualEdits::default(),
        })
    }

    pub fn start_manual(
        &mut self,
        owner: &mut Ja1EditingSession,
    ) -> Result<Option<super::PreparedView>, BundleError> {
        if self.unknown_operation
            && !matches!(
                self.pending_operation,
                Some((_, HostCommand::AcquireManual { .. }))
            )
        {
            return Ok(None);
        }
        if let Some(gate) = &self.manual
            && gate.actor == owner.core().actor_identity()
            && gate.permit.is_current().map_err(BundleError::Operation)?
        {
            return Ok(None);
        }
        self.manual = None;
        // C9 has no absent-suffix/floor/recovery authorization. A first-save or
        // dirty bootstrap must explicitly Save before granting a durable identity.
        let digest = HostSnapshot::capture(owner.core())
            .map_err(host_error)?
            .history_sha256;
        if self.status.association.is_none() || self.status.saved_digest.as_deref() != Some(&digest)
        {
            if self.cut.is_none() {
                self.cut = Some(owner.freeze_host_cut()?);
            }
            return Ok(None);
        }
        if self.status.frozen
            && !self.unknown_operation
            && self.status.association.is_some()
            && !self.status.prepared_selection
            && !self.status.unresolved
        {
            let current = self.foreground_request(HostCommand::CurrentAttachment)?;
            if let Some(committed) = current.switch_attachment
                && committed.switch_generation != 0
            {
                if self.cut.is_none() {
                    self.cut = Some(owner.recapture_host_recovery_cut()?);
                }
                let (reply, view) = self.restore_switch(owner, &committed)?;
                self.accept_status(reply.status);
                return Ok(Some(view));
            }
        }
        let reply = if self.unknown_operation {
            let (operation, command) = self
                .pending_operation
                .clone()
                .ok_or(BundleError::HistoryChanged)?;
            self.client
                .with_manual_editor(self.manual_client.clone())
                .request_operation(command, Some(operation))
                .map_err(host_error)?
        } else {
            self.foreground_request(HostCommand::AcquireManual {
                client: self.manual_client.clone(),
            })?
        };
        if let Some(error) = reply.error {
            self.pending_operation = None;
            self.unknown_operation = false;
            self.accept_status(reply.status);
            return Err(BundleError::Identity(error.to_string()));
        }
        let lease = reply.manual_lease.ok_or(BundleError::HistoryChanged)?;
        let inputs = reply.manual_inputs.ok_or(BundleError::HistoryChanged)?;
        let permit = if let Some(cut) = &self.cut {
            let digest = lease.snapshot.to_string();
            let endpoint = owner.manual_recovery_endpoint(cut, vec![])?;
            let permit = endpoint.finish(
                lease,
                inputs,
                self.context.upgrade().ok_or(BundleError::HistoryChanged)?,
            )?;
            owner.finish_host_manual_recovery(&digest)?;
            permit
        } else {
            owner.bind_manual_producer(
                lease,
                inputs,
                self.context.upgrade().ok_or(BundleError::HistoryChanged)?,
            )?
        };
        self.client = self.client.with_manual_editor(self.manual_client.clone());
        self.manual = Some(super::ManualProducerGate {
            actor: owner.core().actor_identity(),
            permit,
        });
        self.pending_operation = None;
        self.unknown_operation = false;
        self.cut = None;
        self.accept_status(reply.status);
        Ok(None)
    }
    fn drain_manual(&mut self, owner: &Ja1EditingSession) -> Result<(), BundleError> {
        if let Some(worker) = self.manual_inflight.take() {
            let reply = worker
                .join()
                .map_err(|_| BundleError::HistoryChanged)?
                .map_err(host_error)?;
            self.accept_manual_ack(&reply, owner)?;
            self.accept_status(reply.status);
            if let Some(error) = reply.error {
                return Err(BundleError::Identity(error.to_string()));
            }
        }
        if let Some(gate) = &self.manual {
            let messages = gate
                .permit
                .pending()
                .map_err(|e| BundleError::Identity(e.to_string()))?;
            if !messages.is_empty() {
                let reply =
                    request_manual_history(&self.client, self.manual_client.clone(), messages)
                        .map_err(host_error)?;
                self.accept_manual_ack(&reply, owner)?;
                self.accept_status(reply.status);
                if let Some(error) = reply.error {
                    return Err(BundleError::Identity(error.to_string()));
                }
            }
        }
        Ok(())
    }
    pub fn accept_manual_ack(
        &mut self,
        reply: &HostReply,
        owner: &Ja1EditingSession,
    ) -> Result<(), BundleError> {
        if !reply.manual_ack.is_empty() {
            owner.acknowledge_manual(
                &self
                    .manual
                    .as_ref()
                    .ok_or(BundleError::HistoryChanged)?
                    .permit,
                reply.manual_ack.clone(),
            )?;
            self.edits.acknowledged();
        }
        Ok(())
    }

    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn kill_owned_child(&mut self) {
        let child = self.child.as_mut().expect("owned child");
        child.kill().unwrap();
        child.wait().unwrap();
    }
    #[cfg(all(test, target_os = "linux"))]
    pub(super) fn child_id(&self) -> Option<u32> {
        self.child.as_ref().map(Child::id)
    }

    pub(super) fn needs_manual_recovery(&self) -> bool {
        self.cut.is_some()
            && self.manual.is_some()
            && !self.pending_switch()
            && self
                .pending_operation
                .as_ref()
                .is_none_or(|(_, command)| matches!(command, HostCommand::Save { .. }))
    }

    pub(super) fn pending_switch(&self) -> bool {
        self.switch_state == SwitchState::Pending
    }

    pub(super) fn pending_foreground(&self) -> bool {
        self.pending_operation.is_some()
    }

    /// S4b C5 fix 12: the host admits one command at a time and answers a
    /// second one with 429, which this App reads as a refused attachment. A
    /// status heartbeat still in flight would refuse the next command, so a new
    /// command first waits for it. Its reply is older than that command and is
    /// discarded.
    fn take_heartbeat(&mut self) -> Option<StatusLane> {
        self.last_heartbeat = Instant::now();
        self.heartbeat.take()
    }
    pub(crate) fn settle_heartbeat(&mut self) {
        if let Some(heartbeat) = self.take_heartbeat() {
            let _ = heartbeat.join();
        }
    }

    /// JA-1 S6 C2 fix 1: one Studio review control. Like every other
    /// command it first waits for the status heartbeat; a host still busy
    /// with another lane is asked once more, then the person is told to try
    /// again. The reply's status is kept at once.
    pub(super) fn studio_request(&mut self, command: &HostCommand) -> Result<HostReply, HostError> {
        let reply = retry_busy(|| {
            self.settle_heartbeat();
            self.client.request(command.clone())
        })?;
        self.accept_status(reply.status.clone());
        Ok(reply)
    }

    fn foreground_request(&mut self, command: HostCommand) -> Result<HostReply, BundleError> {
        let operation = self.next_operation;
        self.next_operation = operation
            .checked_add(1)
            .ok_or(BundleError::HistoryChanged)?;
        self.pending_operation = Some((operation, command.clone()));
        self.send_operation(command, operation)
    }

    fn send_operation(
        &self,
        command: HostCommand,
        operation: u64,
    ) -> Result<HostReply, BundleError> {
        let client = self.client.with_manual_editor(self.manual_client.clone());
        let client = match &command {
            HostCommand::PrepareOwnedMedia { path, .. } => {
                let mut roots = client.bootstrap().roots;
                roots
                    .read
                    .push(path.parent().ok_or(BundleError::HistoryChanged)?.into());
                client.with_roots(roots)
            }
            HostCommand::FirstSave { destination, .. }
            | HostCommand::SaveAs { destination, .. }
            | HostCommand::RescueTo { destination } => {
                client.admit_destination(destination).map_err(host_error)?
            }
            _ => client,
        };
        let voice = matches!(command, HostCommand::PrepareVoiceTake { .. });
        match client.request_operation(command, Some(operation)) {
            // The client rejects these before sending a request. Retrying the
            // same bytes cannot help, and the existing permit is still valid.
            Err(HostError::Refused(error))
                if voice && matches!(error.code.as_str(), "voice_take" | "snapshot_capacity") =>
            {
                Ok(HostReply {
                    status: self.status.clone(),
                    error: Some(error),
                    ..HostReply::default()
                })
            }
            result => result.map_err(host_error),
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one exhaustive mapping of App choices to host commands"
    )]
    pub fn request(
        &mut self,
        action: Action,
        owner: &mut Ja1EditingSession,
    ) -> Result<HostReply, BundleError> {
        // A status response issued before this command cannot replace its
        // newer metadata, and must not hold the host's one ingress.
        self.settle_heartbeat();
        if matches!(action, Action::Retry)
            && self.unsaved_import_pending()
            && self.pending_operation.is_none()
        {
            return self.resume_unsaved_import(owner);
        }
        if matches!(action, Action::Retry)
            && let Some((installed, _)) = &self.installed_switch
        {
            return Ok(HostReply {
                switch_attachment: Some(installed.clone()),
                status: self.status.clone(),
                ..HostReply::default()
            });
        }
        if matches!(action, Action::Retry)
            && self.unknown_operation
            && matches!(
                self.pending_operation,
                Some((_, HostCommand::AcquireManual { .. }))
            )
        {
            self.start_manual(owner)?;
            return Ok(HostReply {
                status: self.status.clone(),
                ..HostReply::default()
            });
        }
        if self.recovery.is_some() {
            return Err(BundleError::CoreMutationRefused(
                kinewright_core::CoreMutationRefusal::Frozen,
            ));
        }
        let retry_original = matches!(action, Action::Retry)
            && self.unknown_operation
            && self.pending_operation.is_some();
        if self.unknown_operation && !matches!(action, Action::Retry) {
            return Err(BundleError::CoreMutationRefused(
                kinewright_core::CoreMutationRefusal::Frozen,
            ));
        }
        let needs_cut = (matches!(&action, Action::Retry)
            && self.pending_switch()
            && self.status.prepared_selection)
            || matches!(
                &action,
                Action::ImportMedia(_)
                    | Action::ChangeMediaInterpretation(_)
                    | Action::ApplyVoiceTake { .. }
                    | Action::Save
                    | Action::ConfirmSuccessorSave
                    | Action::SaveAs(_)
                    | Action::FirstSave(_)
                    | Action::PreviewRescue
                    | Action::PreviewRecovery(_)
            );
        if needs_cut && self.cut.is_none() {
            self.cut = Some(owner.freeze_host_cut()?);
        }
        if self.read_only() {
            self.edits.abandon_unaccepted();
        }
        if !retry_original {
            self.drain_manual(owner)?;
        }
        if matches!(
            &action,
            Action::SaveAs(_) | Action::FirstSave(_) | Action::OpenRecovery | Action::RescueTo(_)
        ) {
            self.manual = None;
        }
        self.last_heartbeat = Instant::now();
        if !self.status.retention_proven && !retry_original {
            return Err(BundleError::Identity(RETENTION_LOST_TEXT.into()));
        }
        if needs_cut && self.cut.is_none() {
            self.cut = Some(owner.freeze_host_cut()?);
        }
        if needs_cut {
            let _ = owner
                .ensure_host_snapshot(self.cut.as_ref().ok_or(BundleError::HistoryChanged)?)?;
        }
        let snapshot = || -> Result<HostSnapshot, BundleError> {
            if self
                .cut
                .as_ref()
                .is_none_or(|cut| owner.core().change_id().ok() != Some(cut.change()))
            {
                return Err(BundleError::HistoryChanged);
            }
            HostSnapshot::capture(owner.core()).map_err(host_error)
        };
        let command = match action {
            Action::DismissManualNotice
            | Action::StudioVersions(_)
            | Action::StudioEditorial(_)
            | Action::StudioReview(_)
            | Action::StudioRulebook { .. }
            | Action::StudioManualPlayback(_)
            | Action::StudioSelect(_)
            | Action::StudioCompare(_)
            | Action::StudioNotificationSelect(_)
            | Action::StudioEditCopy(_) => {
                return Err(BundleError::HistoryChanged);
            }
            Action::ApplyVoiceTake { target, wav } => {
                let snapshot = snapshot()?;
                self.pending_voice = Some(kinewright_core::MediaSourceFingerprint {
                    content_sha256: Some(kinewright_media::sha256_bytes(&wav)),
                    byte_len: Some(wav.len() as u64),
                });
                HostCommand::prepare_voice_take(self.manual_client.clone(), target, &wav, snapshot)
            }
            Action::ChangeMediaInterpretation(operation) => {
                HostCommand::PrepareMediaInterpretation {
                    client: self.manual_client.clone(),
                    operation: *operation,
                    snapshot: snapshot()?,
                }
            }
            Action::ImportMedia(path) => {
                let asset_id = kinewright_core::AssetId(
                    Self::owner_document(owner)?
                        .media_pool
                        .iter()
                        .map(|asset| asset.id.0)
                        .max()
                        .unwrap_or(0)
                        .checked_add(1)
                        .ok_or(BundleError::Capacity("media asset identity"))?,
                );
                HostCommand::PrepareOwnedMedia {
                    client: self.manual_client.clone(),
                    path,
                    asset_id,
                    snapshot: snapshot()?,
                }
            }
            Action::Save | Action::ConfirmSuccessorSave => HostCommand::Save {
                snapshot: snapshot()?,
            },
            Action::SaveAs(destination) => HostCommand::SaveAs {
                destination,
                snapshot: snapshot()?,
            },
            Action::FirstSave(destination) => HostCommand::FirstSave {
                destination,
                snapshot: snapshot()?,
                source: self.source.clone().ok_or(BundleError::HistoryChanged)?,
                inputs: self.inputs.clone(),
                callback: self
                    .source_server
                    .as_ref()
                    .ok_or(BundleError::HistoryChanged)?
                    .bootstrap(),
            },
            Action::Retry if self.pending_switch() && self.status.frozen => HostCommand::Switch {
                envelope: Box::new(
                    self.switch_envelope
                        .clone()
                        .ok_or(BundleError::HistoryChanged)?,
                ),
            },
            Action::Retry => HostCommand::Retry,
            Action::PreviewRecovery(target) => HostCommand::PreviewRecovery {
                target: target.into(),
                snapshot: snapshot()?,
            },
            Action::OpenRecovery if self.switch_envelope.is_some() => HostCommand::Switch {
                envelope: Box::new(
                    self.switch_envelope
                        .clone()
                        .ok_or(BundleError::HistoryChanged)?,
                ),
            },
            Action::OpenRecovery => HostCommand::OpenRecovery,
            Action::Abandon => HostCommand::Abandon,
            Action::PreviewRescue => HostCommand::PreviewRescue {
                snapshot: snapshot()?,
            },

            Action::ConsentOmission => HostCommand::ConsentOmission,
            Action::RescueTo(destination) => HostCommand::RescueTo { destination },
            Action::Cancel => HostCommand::Cancel,
            Action::PreviewRetirement(branch) => HostCommand::PreviewRetirement { branch },
            Action::RemoveBranch => HostCommand::RemoveBranch,
            Action::PreviewForget => HostCommand::PreviewForget,
            Action::Forget => HostCommand::Forget,
            Action::Reconcile(destination) => HostCommand::Reconcile { destination },
            Action::PreviewRelease(destination) => HostCommand::PreviewRelease { destination },
            Action::Release => HostCommand::Release,
            Action::SaveSession(branch) => HostCommand::SaveSession { branch },
            Action::CloseSession(branch) => HostCommand::CloseSession { branch },
            Action::OpenCapture(_) => {
                return Err(BundleError::Identity(
                    "Open B is handled by the project window".into(),
                ));
            }
        };
        let mut reply = if retry_original {
            let (operation, original) = self
                .pending_operation
                .clone()
                .ok_or(BundleError::HistoryChanged)?;
            self.send_operation(original, operation)?
        } else {
            self.foreground_request(command)?
        };
        // Only this exact foreground result resolves its unknown operation.
        self.unknown_operation = false;
        if self.pending_voice.is_some() && reply.error.is_none() {
            // Keep the exact request for Retry until the grant is verified.
            return Ok(reply);
        }
        self.pending_voice = None;
        self.pending_operation = None;
        if reply.activation.is_some() {
            self.switch_envelope = None;
            self.switch_state = SwitchState::Complete;
            self.prepared_switch = None;
        }
        if let Some(envelope) = &reply.switch_envelope {
            self.switch_envelope = Some(envelope.clone());
            self.switch_state = SwitchState::Pending;
        }
        if let Some(payload) = reply.switch_preview.take() {
            let staged = owner.prepare_gui_switch(payload).and_then(|actor| {
                let view = super::PreparedView::prepare(actor.core())?;
                Ok((actor, view))
            });
            match staged {
                Ok(staged) => self.prepared_switch = Some(staged),
                Err(error) => {
                    self.prepared_switch = None;
                    reply = self.foreground_request(HostCommand::Abandon)?;
                    reply.error = Some(kinewright_agent::writer_host::HostRefusal::new(
                        "switch_prepare",
                        &error.to_string(),
                    ));
                }
            }
        }
        Ok(reply)
    }

    /// Only the foreground action worker confirms the grant. Reusing the exact
    /// operation asks the writer to read the take without issuing another lease.
    pub(super) fn confirm_voice_take(&self, reply: &mut HostReply) -> Result<(), BundleError> {
        let Some((operation, command @ HostCommand::PrepareVoiceTake { .. })) =
            &self.pending_operation
        else {
            return Ok(());
        };
        if !reply.status.retention_proven || reply.error.is_some() {
            return Ok(());
        }
        let current = self.send_operation(command.clone(), *operation)?;
        if !current.status.retention_proven {
            *reply = current;
            return Ok(());
        }
        if current.error.is_some()
            || current.manual_lease != reply.manual_lease
            || current.manual_inputs != reply.manual_inputs
            || current.owned_media != reply.owned_media
            || current.owned_voice_take != reply.owned_voice_take
            || current.status.playback_scope != reply.status.playback_scope
            || current.status.project_id != reply.status.project_id
            || current.status.association != reply.status.association
        {
            return Err(BundleError::HistoryChanged);
        }
        Ok(())
    }

    pub(super) fn voice_take_batch(
        &self,
        reply: &HostReply,
        owner: &Ja1EditingSession,
    ) -> Result<Option<kinewright_core::Command>, BundleError> {
        if self.unknown_operation || self.pending_voice.is_none() {
            return if reply.owned_voice_take.is_none() {
                Ok(None)
            } else {
                Err(BundleError::HistoryChanged)
            };
        }
        let Some((_, HostCommand::PrepareVoiceTake { target, .. })) = &self.pending_operation
        else {
            return Err(BundleError::HistoryChanged);
        };
        let asset = reply
            .owned_media
            .as_ref()
            .ok_or(BundleError::HistoryChanged)?;
        let lease = reply
            .manual_lease
            .as_ref()
            .ok_or(BundleError::HistoryChanged)?;
        let status = &reply.status;
        if reply.owned_voice_take.as_ref() != Some(target)
            || reply.owned_media_edit.is_some()
            || self.pending_voice.as_ref() != Some(&asset.source_fingerprint)
            || lease.client != self.manual_client
            || self
                .cut
                .is_none_or(|cut| cut.change().revision != target.revision)
            || status.project_id != self.status.project_id
            || status.project_id.as_ref() != Some(&lease.state.seed().project)
            || status
                .playback_scope
                .as_ref()
                .is_none_or(|(epoch, inputs)| {
                    *epoch != lease.owner_epoch || inputs != &lease.inputs
                })
            || status.association != self.status.association
            || status.frozen
            || status.choice.is_some()
            || status.unresolved
            || status.prepared_selection
            || reply.unsaved_inputs_refreshed
        {
            return Err(BundleError::HistoryChanged);
        }
        let document = Self::owner_document(owner)?;
        Ok(Some(kinewright_core::Command::DoBatchIfRevision {
            expected: target.revision,
            operations: target.operations(&document, asset)?,
        }))
    }

    pub(super) fn complete_voice_take(&mut self) {
        self.pending_operation = None;
        self.pending_voice = None;
    }

    pub fn pending_count(&self) -> usize {
        self.manual
            .as_ref()
            .and_then(|gate| gate.permit.pending_count().ok())
            .unwrap_or(0)
    }
    pub fn read_only(&self) -> bool {
        self.manual.is_none()
            || self.cut.is_some()
            || self.status.frozen
            || self.status.choice.is_some()
    }

    pub fn manual_save_required(&self) -> bool {
        self.manual.is_none() && !self.status.frozen && self.status.choice.is_none()
    }

    pub(super) fn recovery_reopen_required(&self) -> bool {
        self.recovery_pause == RecoveryPause::ReopenRequired
    }

    pub fn accept_status(&mut self, mut status: HostStatus) {
        self.client = self.client.with_roots(status.admitted_roots.clone());
        if let Some(select) = status.notification_select.take()
            && select.nonce > self.last_select_nonce
        {
            self.last_select_nonce = select.nonce;
            self.notification_select = Some(select);
        }
        self.status = status;
        self.status.frozen |= self.unknown_operation;
        if self.recovery_reopen_required() {
            self.status.frozen = true;
            self.status.message = RECOVERY_REOPEN_TEXT.into();
        }
    }

    /// The frame thread polls only completed work or the child process handle.
    pub fn poll(
        &mut self,
        owner: &mut Ja1EditingSession,
    ) -> Result<Option<HostReply>, BundleError> {
        self.edits.collect_ready();
        // Do not put a UI query behind this frame's pure-Core acceptance work.
        if self.edits.attempt_running() {
            return Ok(None);
        }
        #[cfg(all(test, target_os = "linux"))]
        if self.manual_publication_hold {
            return Ok(None);
        }
        if self
            .hook_inflight
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            let reply = self
                .hook_inflight
                .take()
                .expect("finished hook request")
                .join()
                .map_err(|_| BundleError::HistoryChanged)?
                .map_err(host_error)?;
            self.accept_hook_reply(&reply);
            self.hook_reply = Some(reply.clone());
            return Ok(Some(reply));
        }
        if self.continuation_detached {
            return Ok(None);
        }
        if self.recovery.is_some() {
            return self.poll_manual_recovery(owner);
        }
        if let Some(child) = &mut self.child
            && child.try_wait().map_err(BundleError::Io)?.is_some()
        {
            return Err(BundleError::Identity(RETENTION_LOST_TEXT.into()));
        }
        if self
            .manual_inflight
            .as_ref()
            .is_some_and(JoinHandle::is_finished)
        {
            return self
                .manual_inflight
                .take()
                .expect("finished manual stream")
                .join()
                .map_err(|_| BundleError::HistoryChanged)?
                .map(Some)
                .map_err(host_error);
        }
        if self.manual_inflight.is_none()
            && self.cut.is_none()
            && let Some(gate) = &self.manual
        {
            let messages = gate
                .permit
                .pending()
                .map_err(|e| BundleError::Identity(e.to_string()))?;
            if !messages.is_empty() {
                // Discard the stale status lane; only stream publication replies can mark Saved.
                let stale = self.take_heartbeat();
                let client = self.client.clone();
                let identity = self.manual_client.clone();
                #[cfg(all(test, target_os = "linux"))]
                let after_reply = self.after_first_manual_reply.take();
                self.manual_inflight = Some(std::thread::spawn(move || {
                    if let Some(stale) = stale {
                        let _ = stale.join();
                    }
                    let reply = request_manual_history(&client, identity, messages);
                    #[cfg(all(test, target_os = "linux"))]
                    if let Some(after_reply) = after_reply {
                        after_reply();
                    }
                    reply
                }));
            }
        }
        if self.manual_inflight.is_some() {
            return Ok(None);
        }
        if self.heartbeat.as_ref().is_some_and(JoinHandle::is_finished) {
            let reply = self
                .heartbeat
                .take()
                .expect("completed heartbeat")
                .join()
                .ok()
                .and_then(Result::ok);
            self.last_heartbeat = Instant::now();
            return Ok(reply);
        }
        if self.heartbeat.is_none() && self.last_heartbeat.elapsed() >= Duration::from_secs(1) {
            let client = self.client.clone();
            self.heartbeat = Some(std::thread::spawn(move || {
                client.request(HostCommand::Status)
            }));
        }
        Ok(None)
    }

    /// JA-1 S6 C4: the click this view has not acted on, once.
    pub(super) fn take_notification_click(
        &mut self,
    ) -> Option<kinewright_agent::writer_host::NotificationSelect> {
        self.notification_select.take()
    }

    pub fn recovery_running(&self) -> bool {
        self.recovery.is_some()
    }

    pub fn confirmed_lost(&mut self) -> bool {
        self.child
            .as_mut()
            .is_some_and(|child| child.try_wait().is_ok_and(|status| status.is_some()))
    }

    fn accept_hook_reply(&mut self, reply: &HostReply) {
        if reply.error.is_none() && reply.detached.is_some() {
            self.continuation_detached = true;
            self.heartbeat = None;
        } else if reply.error.is_some() {
            // JA-1 S6 C3: a refused detach carries the host's current work,
            // so the next close shuts down once none is retained.
            self.status = reply.status.clone();
        }
    }
    pub fn request_close(&mut self) -> bool {
        if self.continuation_detached {
            return true;
        }
        if self.shutdown_accepted {
            return true;
        }
        if retains_work(&self.status) {
            if self.hook_inflight.is_none()
                && self
                    .hook_reply
                    .as_ref()
                    .is_none_or(|reply| reply.detached.is_none())
            {
                let _ = self.request_hook(HostCommand::DetachForContinuation);
            }
            return false;
        }
        if !self
            .child
            .as_mut()
            .is_some_and(|child| child.try_wait().is_ok_and(|status| status.is_some()))
        {
            match self.client.request(HostCommand::Shutdown) {
                Ok(reply) if reply.error.is_none() => {}
                Ok(reply) => {
                    // JA-1 S6 C3: the host refuses Shutdown while it retains
                    // a run, a review or a save this view had not seen yet.
                    // Adopt its status and detach; the next close finishes.
                    self.accept_status(reply.status.clone());
                    if retains_work(&self.status) {
                        let _ = self.request_hook(HostCommand::DetachForContinuation);
                    } else {
                        self.hook_reply = Some(reply);
                    }
                    return false;
                }
                Err(_) => return false,
            }
        }
        self.shutdown_accepted = true;
        true
    }

    pub fn close(&mut self) -> bool {
        if !self.request_close() {
            return false;
        }
        if self.continuation_detached {
            self.source_server = None;
            if let Some(mut child) = self.child.take() {
                // The retained host outlives this view; reap its eventual exit.
                drop(std::thread::spawn(move || {
                    let _ = child.wait();
                }));
            }
            return true;
        }
        self.source_server = None;
        if let Some(child) = &mut self.child {
            let deadline = Instant::now() + Duration::from_secs(5);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    Ok(None) if Instant::now() < deadline => {
                        std::thread::park_timeout(Duration::from_millis(5));
                    }
                    Ok(None) | Err(_) => {
                        let _ = child.kill();
                        let _ = child.wait();
                        break;
                    }
                }
            }
        }
        true
    }

    pub(super) fn request_hook(&mut self, command: HostCommand) -> Result<(), BundleError> {
        if self.hook_inflight.is_some()
            || self.unknown_operation
            || self.recovery.is_some()
            || self.manual_inflight.is_some()
        {
            return Err(BundleError::Unsettled);
        }
        let client = self.client.clone();
        self.hook_reply = None;
        let stale = self.take_heartbeat();
        self.hook_inflight = Some(std::thread::spawn(move || {
            if let Some(stale) = stale {
                let _ = stale.join();
            }
            client.request(command)
        }));
        Ok(())
    }
    #[allow(
        dead_code,
        reason = "C6 consumes the sequenced run and attention reply without a second event loop"
    )]
    pub(super) fn take_hook_reply(&mut self) -> Option<HostReply> {
        self.hook_reply.take()
    }
    /// A detach request is in flight or confirmed.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fn detach_requested(&self) -> bool {
        self.hook_inflight.is_some() || self.continuation_detached
    }
    pub(super) fn continuation_pending(&self) -> bool {
        retains_work(&self.status) && !self.continuation_detached
    }
    #[allow(
        dead_code,
        reason = "C6 keeps this private capability outside the closing project and uses it for reattach"
    )]
    pub(super) fn continuation_issuer(&self) -> Option<kinewright_agent::writer_host::HostIssuer> {
        self.issuer.clone()
    }

    #[allow(clippy::too_many_lines)]
    pub fn show(&self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        let pending = if self.edits.attempt_running() {
            0
        } else {
            self.pending_count()
        };
        if self.edits.notice().is_none()
            && !self.read_only()
            && let Some(message) = self.edits.message()
        {
            ui.label(message);
        }
        if pending > 0 && !self.recovery_reopen_required() {
            ui.label(format!("{pending} manual edits pending durable save. Preview is local; these edits are not Saved yet."));
        }
        if self.manual_save_required() {
            ui.label(super::MANUAL_SAVE_REQUIRED_TEXT);
            if self.status.association.is_some() {
                if ui.button("Save").clicked() {
                    action = Some(Action::Save);
                }
            } else if ui.button("Save As…").clicked()
                && let Some(path) = rfd::FileDialog::new()
                    .add_filter("Kinewright project", &["kinewright"])
                    .save_file()
            {
                action = Some(Action::FirstSave(path));
            }
        }
        ui.label(&self.status.selection_availability);
        ui.label(&self.status.save_disclosure);
        match self.status.choice {
            Some(HostChoiceKind::Recovery) => {
                if ui
                    .button("Save current work, then open recovery point")
                    .clicked()
                {
                    action = Some(Action::OpenRecovery);
                }
            }
            Some(HostChoiceKind::Rescue) => {
                let omission = self.status.rescue_omission_accepted;
                let needs_omission = self.status.rescue_omission_required;
                for text in &self.status.rescue_omissions {
                    ui.label(text);
                }
                if needs_omission
                    && !omission
                    && ui
                        .button("Omit these unavailable recovery points")
                        .clicked()
                {
                    action = Some(Action::ConsentOmission);
                }
                if (!needs_omission || omission)
                    && ui.button("Save rescue copy to…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("Kinewright project", &["kinewright"])
                        .save_file()
                {
                    action = Some(Action::RescueTo(path));
                }
            }
            Some(HostChoiceKind::Remove) => {
                if ui.button("Confirm working branch loss").clicked() {
                    action = Some(Action::RemoveBranch);
                }
            }
            Some(HostChoiceKind::Forget) => {
                if ui
                    .button("Forget the older recovery point from A")
                    .clicked()
                {
                    action = Some(Action::Forget);
                }
            }
            Some(HostChoiceKind::Release) => {
                if ui.button("Release completed destination owner").clicked() {
                    action = Some(Action::Release);
                }
            }
            None => {
                if ui.button("Retry A / selection").clicked() {
                    action = Some(Action::Retry);
                }
                if self.status.unresolved && ui.button("Save rescue copy").clicked() {
                    action = Some(Action::PreviewRescue);
                }
                for failure in &self.status.retained_task_failures {
                    ui.label(&failure.disclosure);
                }
                if !self.status.frozen {
                    for (index, point) in self.status.recovery_points.iter().enumerate() {
                        if ui
                            .button(format!("Open rebound recovery point {}", index + 1))
                            .clicked()
                        {
                            action = Some(Action::PreviewRecovery(point.clone().into()));
                        }
                    }
                    for work in &self.status.retained_task_work {
                        ui.label(&work.disclosure);
                        if work.stopped
                            && work.cleanup_settled
                            && work.available
                            && !work.open_on_timeline
                            && work.reviewed_on.is_none()
                            && !self
                                .status
                                .retained_task_failures
                                .iter()
                                .any(|failure| failure.blocks_branch(&work.source.branch))
                            && ui
                                .button(format!(
                                    "Save current edit, then open {}",
                                    work.source.branch.as_str()
                                ))
                                .clicked()
                        {
                            action = Some(Action::PreviewRecovery(kinewright_project::bundle_recovery::RecoverySelection::WorkingBranch(work.source.branch.clone())));
                        }
                    }
                    for (branch, _, blockers) in &self.status.branches {
                        ui.label(format!(
                            "Working branch {}: {}",
                            branch.as_str(),
                            blockers.join(" ")
                        ));
                        if blockers.is_empty()
                            && !self.status.retained_task_branches.contains(branch)
                            && !self
                                .status
                                .retained_task_failures
                                .iter()
                                .any(|failure| failure.branch.is_none())
                            && ui
                                .button(format!("Save current edit, then open {}", branch.as_str()))
                                .clicked()
                        {
                            action = Some(Action::PreviewRecovery(kinewright_project::bundle_recovery::RecoverySelection::WorkingBranch(branch.clone())));
                        }
                        if self.status.retirement_candidates.contains(branch)
                            && ui
                                .button(format!("Remove this working branch {}", branch.as_str()))
                                .clicked()
                        {
                            action = Some(Action::PreviewRetirement(branch.clone()));
                        }
                        if !blockers.is_empty() {
                            ui.label("This branch is in use by a session or specialist base. Save or close that session first.");
                            if ui
                                .button(format!("Save this session: {}", branch.as_str()))
                                .clicked()
                            {
                                action = Some(Action::SaveSession(branch.clone()));
                            }
                            if ui
                                .button(format!("Close this session: {}", branch.as_str()))
                                .clicked()
                            {
                                action = Some(Action::CloseSession(branch.clone()));
                            }
                        }
                    }
                    if ui
                        .button("Forget the older recovery point from A…")
                        .clicked()
                    {
                        action = Some(Action::PreviewForget);
                    }
                }
                for (path, _) in &self.status.destinations {
                    if ui
                        .button(format!("Open B read-only: {}", path.display()))
                        .clicked()
                    {
                        action = Some(Action::OpenCapture(path.clone()));
                    }
                    if ui.button(format!("Check {}", path.display())).clicked() {
                        action = Some(Action::Reconcile(path.clone()));
                    }
                    if ui
                        .button(format!("Release completed copy {}…", path.display()))
                        .clicked()
                    {
                        action = Some(Action::PreviewRelease(path.clone()));
                    }
                }
            }
        }
        if self.status.choice.is_some() && ui.button("Cancel").clicked() {
            action = Some(Action::Cancel);
        }
        if self.status.prepared_selection && !self.status.unresolved {
            ui.label("Abandoning the selection lets a session-only point go. A crash can lose it.");
            if ui.button("Abandon this selection explicitly").clicked() {
                action = Some(Action::Abandon);
            }
        }
        action
    }
}

fn request_manual_history(
    client: &HostClient,
    identity: String,
    messages: Vec<EncodedMessage>,
) -> Result<HostReply, HostError> {
    let packet_count = messages.len();
    let send = |command| {
        let reply = client.request(command)?;
        let acknowledged = reply.manual_ack.len();
        let valid = match (reply.error.is_some(), reply.manual_unattempted) {
            (false, None) => acknowledged == packet_count,
            (true, Some(unattempted)) => {
                packet_count.checked_sub(acknowledged + 1) == Some(unattempted)
            }
            (true, None) => acknowledged == 0,
            (false, Some(_)) => false,
        };
        if !valid {
            return Err(HostError::Protocol("invalid manual history reply".into()));
        }
        Ok(reply)
    };
    let command = HostCommand::CommitHistory {
        client: identity,
        messages,
    };
    let reply = send(command.clone())?;
    if reply.status.retention_proven
        && reply.manual_unattempted.is_none()
        && reply
            .error
            .as_ref()
            .is_some_and(|error| error.code == "durability_unknown")
    {
        // Only this publication door can settle the live writer's candidate.
        // Resend the same immutable packets once before exposing recovery.
        return send(command);
    }
    // A refused command and its original suffix stay in the outbox for recovery.
    Ok(reply)
}

/// The person's data root, named here for the host: review and media in the
/// host read only the root they are given, so no test build discovers it.
#[cfg(not(test))]
pub(crate) fn person_data_dir() -> Result<PathBuf, BundleError> {
    kinewright_media::default_data_dir().map_err(|error| BundleError::Identity(error.to_string()))
}

/// JA-1 S6 C3: closing the window detaches instead of shutting down while
/// the host retains a continuation run, an active review or a running save.
fn retains_work(status: &HostStatus) -> bool {
    status.continuation_runs > 0
        || status.review_active
        || matches!(
            status.sealed_save,
            Some(kinewright_project::review_job::delivery::SealedSaveStatus::Saving { .. })
        )
}

/// What a Studio control says when the host stayed busy.
pub(crate) const HOST_BUSY: &str = "The writer host is busy; try again.";
const BUSY_CODE: &str = "host_busy";

/// Send once, and once more if the host answered busy (`429`); a second
/// busy answer becomes [`HOST_BUSY`].
fn retry_busy(
    mut send: impl FnMut() -> Result<HostReply, HostError>,
) -> Result<HostReply, HostError> {
    for _ in 0..2 {
        match send() {
            Err(HostError::Refused(refusal)) if refusal.code == BUSY_CODE => {}
            other => return other,
        }
    }
    Err(HostError::Refused(
        kinewright_agent::writer_host::HostRefusal {
            code: BUSY_CODE.into(),
            message: HOST_BUSY.into(),
            native_code: None,
        },
    ))
}

/// The words a person reads for a refused Studio control: the host's own
/// message, without its error-kind prefix.
pub(crate) fn refusal_words(refusal: &kinewright_agent::writer_host::HostRefusal) -> String {
    let prefix = format!("{}: ", refusal.code);
    refusal
        .message
        .strip_prefix(&prefix)
        .unwrap_or(&refusal.message)
        .to_owned()
}

#[allow(
    clippy::needless_pass_by_value,
    reason = "map_err consumes the owned transport error at this boundary"
)]
fn host_error(error: HostError) -> BundleError {
    BundleError::Identity(error.to_string())
}

pub(super) fn executable() -> PathBuf {
    let name = if cfg!(windows) {
        "kinewright.exe"
    } else {
        "kinewright"
    };
    #[cfg(test)]
    if let Some(path) = std::env::current_exe()
        .ok()
        .and_then(|path| path.parent()?.parent().map(|parent| parent.join(name)))
        && path.is_file()
    {
        return path;
    }
    std::env::current_exe()
        .ok()
        .and_then(|path| path.parent().map(|parent| parent.join(name)))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from(name))
}

#[cfg(test)]
mod close_rule_tests {
    use super::{HostStatus, retains_work};
    use kinewright_project::review_job::delivery::SealedSaveStatus;

    // JA-1 S6 C3: a run, an active review or a running save keeps the host;
    // nothing else does, and a finished save never does.
    #[test]
    fn s6_c3_close_detaches_only_for_retained_work() {
        assert!(!retains_work(&HostStatus::default()));
        let run = HostStatus {
            continuation_runs: 1,
            ..HostStatus::default()
        };
        assert!(retains_work(&run));
        let review = HostStatus {
            review_active: true,
            ..HostStatus::default()
        };
        assert!(retains_work(&review));
        let saving = HostStatus {
            sealed_save: Some(SealedSaveStatus::Saving {
                name: "cut.mp4".into(),
            }),
            ..HostStatus::default()
        };
        assert!(retains_work(&saving));
        let saved = HostStatus {
            sealed_save: Some(SealedSaveStatus::Saved {
                path: "cut.mp4".into(),
            }),
            ..HostStatus::default()
        };
        assert!(!retains_work(&saved));
    }
}

#[cfg(test)]
mod studio_request_tests {
    use super::*;

    fn busy() -> Result<HostReply, HostError> {
        Err(HostError::Refused(
            kinewright_agent::writer_host::HostRefusal {
                code: BUSY_CODE.into(),
                message: "The host is busy. This request has not been dispatched.".into(),
                native_code: None,
            },
        ))
    }

    #[test]
    fn ja1_s6_c2_fix1_a_busy_host_is_asked_once_more_then_named() {
        let mut calls = 0;
        let reply = retry_busy(|| {
            calls += 1;
            if calls == 1 {
                busy()
            } else {
                Ok(HostReply::default())
            }
        });
        assert!(reply.is_ok() && calls == 2, "S6F1_RETRIED_ONCE");
        let mut calls = 0;
        let Err(HostError::Refused(refusal)) = retry_busy(|| {
            calls += 1;
            busy()
        }) else {
            panic!("S6F1_BUSY_TWICE_REFUSES");
        };
        assert_eq!(calls, 2, "S6F1_NEVER_A_THIRD_TRY");
        assert_eq!(refusal_words(&refusal), HOST_BUSY, "S6F1_BUSY_WORDS");
    }

    #[test]
    fn ja1_s6_c2_fix1_refusal_words_drop_the_kind() {
        let refusal = kinewright_agent::writer_host::HostRefusal {
            code: "identity_refused".into(),
            message: "identity_refused: Choose a folder outside the project.".into(),
            native_code: None,
        };
        assert_eq!(
            refusal_words(&refusal),
            "Choose a folder outside the project."
        );
    }
}
