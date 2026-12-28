//! One editor and one host shadow. No subscriber is a durable transport.
use super::{
    HostAuth, HostCommand, HostCommandOwner, HostError, HostRefusal, HostReply, SessionRoots,
};
use kinewright_core::{Command, Event, MediaAsset, Query, QueryResult};
use kinewright_project::operation_protocol::EncodedMessage;
use kinewright_project::operation_protocol::Lease as ManualLease;
use kinewright_project::{bundle::BundleError, owned_inputs::OwnedInputRef};

#[derive(Debug, Clone, serde::Serialize)]
pub(super) struct ForegroundOwner {
    pub attachment: Option<super::auth::AttachmentId>,
    pub client: String,
}
pub(super) fn command_client(command: &HostCommand) -> Option<&str> {
    match command {
        HostCommand::AcquireManual { client }
        | HostCommand::CommitHistory { client, .. }
        | HostCommand::PrepareOwnedMedia { client, .. }
        | HostCommand::PrepareVoiceTake { client, .. }
        | HostCommand::PrepareMediaInterpretation { client, .. }
        | HostCommand::BeginRecovery { client, .. }
        | HostCommand::ConfirmSwitch { client, .. } => Some(client.as_str()),
        HostCommand::PublishBarrier { barrier } | HostCommand::ConfirmBarrier { barrier, .. } => {
            Some(barrier.client.as_str())
        }
        _ => None,
    }
}

pub(super) fn connector_command(command: &HostCommand) -> bool {
    matches!(
        command,
        HostCommand::IssueMetadataIssuer { .. }
            | HostCommand::DispatchOrchestration { .. }
            | HostCommand::ObserveRun { .. }
            | HostCommand::ReadExposureProposal { .. }
            | HostCommand::SaveExposureVersions { .. }
            | HostCommand::ResolveAttention { .. }
            | HostCommand::DetachForContinuation
            | HostCommand::ReviseCut { .. }
            | HostCommand::Metadata { .. }
            | HostCommand::AdmitFeedbackEvidence { .. }
            | HostCommand::VoiceReceipt { .. }
            | HostCommand::AcknowledgeVoice { .. }
            | HostCommand::StartTranscription { .. }
            | HostCommand::VoiceStatus { .. }
            | HostCommand::ChooseTranscript { .. }
            | HostCommand::ReadVoiceRange { .. }
            | HostCommand::ListFeedback
            | HostCommand::ListVersions
            | HostCommand::ReadEditorial { .. }
            | HostCommand::DecideRulebook { .. }
            | HostCommand::Review(_)
            | HostCommand::ReadSnapshot { .. }
            | HostCommand::LeaseSnapshot { .. }
            | HostCommand::LeaseCurrentEdit { .. }
            | HostCommand::SnapshotLeaseStatus { .. }
            | HostCommand::ReleaseSnapshot { .. }
            | HostCommand::ReadFeedbackEvidence { .. }
            | HostCommand::ReadFeedbackView { .. }
            | HostCommand::ReadFeedback { .. }
            | HostCommand::ResolveFeedback { .. }
            | HostCommand::ReadSubmittedBatch { .. }
            | HostCommand::Attach
            | HostCommand::CurrentAttachment
            | HostCommand::SwitchReceipt { .. }
            | HostCommand::Status
            | HostCommand::ReadHistory
            | HostCommand::Detach
            | HostCommand::StartSession { .. }
            | HostCommand::StartScripted { .. }
            | HostCommand::ReopenScripted { .. }
            | HostCommand::SendMessage { .. }
            | HostCommand::InterruptSession { .. }
            | HostCommand::SessionStatus { .. }
            | HostCommand::SaveSession { .. }
            | HostCommand::CloseSession { .. }
    )
}
impl HostCommandOwner {
    pub(super) fn operation_client<'a>(
        &self,
        command: &HostCommand,
        editor: Option<&'a str>,
    ) -> Result<&'a str, HostError> {
        let client = editor
            .filter(|client| (32..=128).contains(&client.len()))
            .ok_or_else(|| {
                HostRefusal::new("manual_client", "private GUI operation identity required")
            })?;
        if self
            .manual
            .as_ref()
            .is_some_and(|lease| lease.client != client)
        {
            return Err(HostRefusal::new(
                "manual_busy",
                "foreground operation belongs to the active manual lease client",
            )
            .into());
        }
        let command_client = command_client(command);
        if command_client.is_some_and(|expected| expected != client) {
            return Err(HostRefusal::new(
                "manual_client",
                "command and foreground operation must use the same client",
            )
            .into());
        }
        Ok(client)
    }

    pub(super) fn execute_operation(
        &mut self,
        command: HostCommand,
        roots: SessionRoots,
        editor: Option<&str>,
        operation: Option<u64>,
    ) -> HostReply {
        let Some(operation) = operation else {
            return self.execute_client(command, roots, editor);
        };
        let checked = (|| -> Result<_, HostError> {
            let client = self.operation_client(&command, editor)?;
            if matches!(command, HostCommand::PrepareVoiceTake { .. }) {
                command.check_snapshot_capacity()?;
            }
            let digest = super::protocol::json_digest(&(&command, &roots))?;
            let acquiring =
                self.manual.is_none() && matches!(command, HostCommand::AcquireManual { .. });
            if !acquiring
                && let Some((previous_client, previous, payload, reply)) = &self.foreground_reply
            {
                if previous_client != client
                    || operation < *previous
                    || (operation == *previous && *payload != digest)
                {
                    return Err(HostRefusal::new(
                        "operation_changed",
                        "retry must preserve the client, operation and payload",
                    )
                    .into());
                }
                if operation == *previous {
                    let mut reply = reply.clone();
                    self.prove_retention()?;
                    reply.status = self.status();
                    if matches!(command, HostCommand::PrepareVoiceTake { .. })
                        && self.verify_voice_grant(&reply).is_err()
                    {
                        return Err(HostRefusal::new(
                            "operation_changed",
                            "Could not verify the recording, the voice take or permission to edit.",
                        )
                        .into());
                    }
                    return Ok((client.to_owned(), digest, Some(reply)));
                }
            }
            Ok((client.to_owned(), digest, None))
        })();
        let (client, digest, retained) = match checked {
            Ok(value) => value,
            Err(error) => {
                return HostReply {
                    status: self.status(),
                    error: Some(error.refusal()),
                    ..HostReply::default()
                };
            }
        };
        if let Some(reply) = retained {
            return reply;
        }
        // A later authenticated operation acknowledges delivery of the previous
        // result. Release its full capture before preparing another one, while
        // retaining the client/sequence/digest fence even if this operation fails.
        if let Some((_, _, _, previous)) = &mut self.foreground_reply
            && (previous.history.is_some()
                || previous.switch_attachment.is_some()
                || previous.switch_preview.is_some())
        {
            *previous = HostReply {
                error: Some(HostRefusal::new(
                    "operation_changed",
                    "a later operation acknowledged this result",
                )),
                ..HostReply::default()
            };
        }
        let reply = self.execute_client(command, roots, editor);
        if reply.error.is_none() {
            self.foreground_reply = Some((client, operation, digest, reply.clone()));
        }
        reply
    }

    fn verify_voice_grant(&self, reply: &HostReply) -> Result<(), BundleError> {
        let owner = self.owner.as_ref().ok_or(BundleError::HistoryChanged)?;
        let lease = self.manual.as_deref().ok_or(BundleError::HistoryChanged)?;
        let prepared = self
            .prepared_owned_media
            .as_ref()
            .ok_or(BundleError::HistoryChanged)?;
        let store = owner.store()?;
        if reply.status.frozen
            || reply.status.choice.is_some()
            || reply.status.unresolved
            || reply.status.prepared_selection
            || reply.manual_lease.as_ref() != Some(lease)
            || reply.owned_media.as_ref() != Some(&prepared.asset)
            || reply.manual_inputs.as_ref() != Some(&prepared.manifest)
            || lease.inputs != prepared.inputs_ref
            || owner.current_inputs_ref() != &lease.inputs
            || store.owner_epoch() != lease.owner_epoch
            || owner.manual_switch_generation()? != lease.switch_generation
            || owner
                .core()
                .snapshot_identity()
                .map_err(BundleError::Operation)?
                != lease.snapshot
        {
            return Err(BundleError::HistoryChanged);
        }
        let target = reply
            .owned_voice_take
            .as_ref()
            .ok_or(BundleError::HistoryChanged)?;
        let Event::QueryResult(QueryResult::Document(document)) = owner
            .core()
            .request(Command::Query(Query::Document))
            .map_err(|refusal| BundleError::Operation(refusal.error))?
        else {
            return Err(BundleError::HistoryChanged);
        };
        let recording = document
            .asset(target.source)
            .filter(|asset| asset.source_fingerprint == target.fingerprint)
            .ok_or(BundleError::HistoryChanged)?;
        let lease_media = |asset: &MediaAsset| {
            let entry = prepared
                .manifest
                .entries
                .iter()
                .find(|entry| entry.matches_media_asset(asset))
                .ok_or(BundleError::HistoryChanged)?;
            store.lease_input(&OwnedInputRef {
                manifest_ref: lease.inputs.clone(),
                entry: entry.clone(),
            })
        };
        let source = lease_media(recording)?;
        let mut take = lease_media(&prepared.asset)?;
        if std::io::copy(&mut take, &mut std::io::sink())?
            != take.identity().entry.object.byte_length
        {
            return Err(BundleError::HistoryChanged);
        }
        take.certified_source()?.verify_unchanged()?;
        source.certified_source()?.verify_unchanged()
    }

    pub(super) fn execute_client(
        &mut self,
        command: HostCommand,
        roots: SessionRoots,
        editor: Option<&str>,
    ) -> HostReply {
        if self
            .manual
            .as_ref()
            .is_some_and(|lease| editor != Some(lease.client.as_str()))
            && !connector_command(&command)
            && !matches!(
                &command,
                HostCommand::AcquireManual { .. } | HostCommand::CommitHistory { .. }
            )
        {
            return HostReply {
                status: super::HostStatus::default(),
                error: Some(HostRefusal::new(
                    "manual_editor",
                    "this read/comment attachment cannot control the manual editor",
                )),
                ..HostReply::default()
            };
        }
        self.execute(command, roots)
    }

    pub(super) fn acquire_manual(&mut self, client: String) -> Result<ManualLease, HostError> {
        if !(32..=128).contains(&client.len())
            || !client
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
        {
            return Err(HostRefusal::new(
                "manual_client",
                "a private attachment identity is required",
            )
            .into());
        }
        if self.switch_frozen {
            return Err(HostRefusal::new(
                "switch_frozen",
                "restore and confirm the current working edit before acquiring authority",
            )
            .into());
        }
        if self.recovering {
            return Err(HostRefusal::new(
                "recovery_frozen",
                self.recovery_frozen_message("shared recovery has not been confirmed"),
            )
            .into());
        }
        if self.manual.is_some() {
            return Err(HostRefusal::new(
                "manual_busy",
                "another manual editor already holds this attachment",
            )
            .into());
        }
        let token = serde_json::to_value(HostAuth::generate()?)?
            .as_str()
            .ok_or_else(|| HostError::Protocol("manual token".into()))?
            .to_owned();
        let next = self
            .next_manual_generation
            .checked_add(1)
            .ok_or_else(|| HostError::Protocol("manual lease generation exhausted".into()))?;
        let mut lease = self.owner_mut()?.issue_manual_lease(client, token)?;
        lease.generation = self.next_manual_generation;
        self.next_manual_generation = next;
        self.manual = Some(self.owner()?.manual_authority(lease.clone())?);
        Ok(lease)
    }
    pub(super) fn commit_history(
        &mut self,
        client: &str,
        messages: &[EncodedMessage],
        reply: &mut HostReply,
    ) -> Result<(), HostError> {
        if messages.len() > kinewright_project::operation_protocol::PENDING_COMMANDS
            || messages
                .iter()
                .try_fold(0_u64, |n, message| n.checked_add(message.byte_len()))
                .is_none_or(|n| n > kinewright_project::operation_protocol::PENDING_BYTES)
        {
            return Err(HostRefusal::new(
                "manual_capacity",
                "manual ingress exceeds its reserved capacity",
            )
            .into());
        }
        self.manual
            .as_ref()
            .filter(|lease| lease.client == client)
            .ok_or_else(|| {
                HostRefusal::new("manual_lease", "this client has no manual editor lease")
            })?;
        let authority = self.manual.take().expect("verified manual client");
        #[cfg(all(target_os = "linux", feature = "test-util"))]
        let fault = self.manual_root_fault.take().map(|(point, attempts)| {
            if attempts > 1 {
                self.manual_root_fault = Some((point, attempts - 1));
            }
            point
        });
        let mut commit = || {
            self.owner_mut().and_then(|owner| {
                owner
                    .commit_manual_history_group(&authority, messages)
                    .map_err(HostError::from)
            })
        };
        #[cfg(all(target_os = "linux", feature = "test-util"))]
        let outcome = match fault {
            Some(point) => kinewright_project::io_observer::fail_once(point, commit),
            None => commit(),
        };
        #[cfg(not(all(target_os = "linux", feature = "test-util")))]
        let outcome = commit();
        self.manual = Some(authority);
        let outcome = outcome?;
        if let Some(report) = outcome.report {
            self.saved(&report, reply, false)?;
        }
        reply.manual_ack = outcome.receipts;
        if !reply.manual_ack.is_empty() {
            self.prepared_owned_media = None;
        }
        if let Some(refusal) = outcome.refusal {
            reply.manual_unattempted = Some(messages.len() - reply.manual_ack.len() - 1);
            return Err(refusal.into());
        }
        self.message = "Accepted manual history is durably saved.".into();
        Ok(())
    }
}
