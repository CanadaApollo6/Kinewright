//! Studio controls. The GUI keeps its originating source and manual actors until explicit Close.
use eframe::egui;
use kinewright_core::{
    AttachmentState, Command, Document, Event, Query, QueryResult, TimelineRevision,
};
use kinewright_project::operation_actor::Core;
use kinewright_project::{
    bundle::{BundleError, PublicationState},
    bundle_copy::CopyStatus,
    bundle_records::{BranchId, ObjectRef, ProjectId},
    bundle_recovery::RecoverySelection,
    bundle_rescue::{RescueConsent, RescueEligibility, RescueProbe, RescueSelection},
    bundle_switch::ProjectSelectionResult,
    editing_session::{Ja1EditingSession, VoiceTakeTarget},
    editorial::{EditorialAudit, RulebookDecision, RulebookProposal},
    storage_budget::StorageLimits,
    studio_records::SnapshotKey,
};
use std::fmt::Write as _;
#[path = "ja1_host.rs"]
mod host;
#[cfg(all(test, target_os = "linux"))]
pub(crate) use host::SCHEDULER_SETTINGS;
#[cfg(test)]
pub(crate) use host::test_scheduler_folder;
#[path = "host_snapshot.rs"]
mod host_snapshot;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

const MANUAL_SAVE_REQUIRED_TEXT: &str =
    "Save once to keep editing here; until then this timeline is read-only.";

fn manual_status_message(message: &str, has_manual_gate: bool) -> String {
    let message = message
        .strip_suffix(MANUAL_SAVE_REQUIRED_TEXT)
        .map_or(message, str::trim_end);
    if has_manual_gate {
        message.into()
    } else {
        format!("{message} {MANUAL_SAVE_REQUIRED_TEXT}")
    }
}

pub(crate) struct PreparedView {
    pub core: Core,
    pub events: crossbeam_channel::Receiver<kinewright_project::operation_actor::Notification>,
    pub document: Arc<Document>,
    pub revision: TimelineRevision,
}
impl PreparedView {
    fn prepare(core: &Core) -> Result<Self, BundleError> {
        let events = core
            .subscribe()
            .map_err(|e| BundleError::Corrupt(e.to_string()))?;
        let Event::QueryResult(QueryResult::Snapshot { document, revision }) = core
            .request(Command::Query(Query::Snapshot))
            .map_err(|e| BundleError::Corrupt(e.to_string()))?
        else {
            return Err(BundleError::HistoryBarrierInvariant);
        };
        Ok(Self {
            core: core.clone(),
            events,
            document,
            revision,
        })
    }
}

pub(crate) struct EditorialDetails {
    pub project: ProjectId,
    pub version: Option<SnapshotKey>,
    pub audit: Option<EditorialAudit>,
    pub proposal: Option<(ObjectRef, RulebookProposal)>,
    pub annotations: Option<kinewright_project::review_job::ReviewAnnotationFields>,
    /// The selected version's seal receipt.
    pub receipt: Option<kinewright_project::review_job::ReviewReceipt>,
}

pub(crate) enum Action {
    DismissManualNotice,
    /// The version list, and the review of the selected version.
    StudioVersions(Option<SnapshotKey>),
    StudioEditorial(Option<SnapshotKey>),
    StudioReview(Box<crate::studio_review::ReviewAction>),
    StudioRulebook {
        decision: RulebookDecision,
        version: Option<SnapshotKey>,
    },
    StudioManualPlayback(Arc<Document>),
    StudioSelect(kinewright_project::studio_records::SnapshotKey),
    StudioCompare(Box<crate::comparison::SavedRequest>),
    /// JA-1 S6 C4: a desktop notification click; selects its version only
    /// when the click's digest is that version's sealed receipt.
    StudioNotificationSelect(kinewright_agent::writer_host::NotificationSelect),
    StudioEditCopy(kinewright_project::studio_records::SnapshotKey),
    ImportMedia(PathBuf),
    ChangeMediaInterpretation(Box<kinewright_core::Operation>),
    ApplyVoiceTake {
        target: VoiceTakeTarget,
        wav: Arc<Vec<u8>>,
    },
    Save,
    ConfirmSuccessorSave,
    SaveAs(PathBuf),
    FirstSave(PathBuf),
    Retry,
    PreviewRecovery(RecoverySelection),
    OpenRecovery,
    Abandon,
    PreviewRescue,

    ConsentOmission,
    RescueTo(PathBuf),
    Cancel,
    PreviewRetirement(BranchId),
    RemoveBranch,
    PreviewForget,
    Forget,
    Reconcile(PathBuf),
    PreviewRelease(PathBuf),
    Release,
    SaveSession(BranchId),
    CloseSession(BranchId),
    OpenCapture(PathBuf),
}
impl Action {
    /// Recovery and rescue controls must remain reachable when a value cannot be accepted.
    pub(crate) fn waits_for_manual_values(&self) -> bool {
        match self {
            Self::StudioManualPlayback(_)
            | Self::StudioEditCopy(_)
            | Self::ImportMedia(_)
            | Self::ChangeMediaInterpretation(_)
            | Self::ApplyVoiceTake { .. }
            | Self::Save
            | Self::ConfirmSuccessorSave
            | Self::SaveAs(_)
            | Self::FirstSave(_)
            | Self::PreviewRecovery(_)
            | Self::PreviewRetirement(_)
            | Self::PreviewForget
            | Self::PreviewRelease(_) => true,
            Self::DismissManualNotice
            | Self::StudioVersions(_)
            | Self::StudioEditorial(_)
            | Self::StudioReview(_)
            | Self::StudioRulebook { .. }
            | Self::StudioSelect(_)
            | Self::StudioCompare(_)
            | Self::StudioNotificationSelect(_)
            | Self::Retry
            | Self::OpenRecovery
            | Self::Abandon
            | Self::PreviewRescue
            | Self::ConsentOmission
            | Self::RescueTo(_)
            | Self::Cancel
            | Self::RemoveBranch
            | Self::Forget
            | Self::Reconcile(_)
            | Self::Release
            | Self::SaveSession(_)
            | Self::CloseSession(_)
            | Self::OpenCapture(_) => false,
        }
    }
    /// Whether this action keeps the project's identity and session, so it may
    /// run while a spoken note is recording. Anything else can move the
    /// project (Save As, recovery, rescue, a retried switch, a Save that
    /// completes a confirmed successor Save As) or end a session.
    pub(crate) fn keeps_identity(&self) -> bool {
        matches!(
            self,
            Self::DismissManualNotice
                | Self::StudioVersions(_)
                | Self::StudioEditorial(_)
                | Self::StudioReview(_)
                | Self::StudioRulebook { .. }
                | Self::StudioManualPlayback(_)
                | Self::StudioSelect(_)
                | Self::StudioCompare(_)
                | Self::StudioNotificationSelect(_)
                | Self::ImportMedia(_)
                | Self::ChangeMediaInterpretation(_)
                | Self::ApplyVoiceTake { .. }
                | Self::PreviewRecovery(_)
                | Self::PreviewRescue
                | Self::PreviewRetirement(_)
                | Self::PreviewForget
                | Self::PreviewRelease(_)
                | Self::ConsentOmission
                | Self::Cancel
        )
    }
}
/// JA-1 S6 C4: the version a notification click selects: the sealed version
/// with exactly the clicked key and receipt digest, else none. Never "the
/// newest".
pub(crate) fn notification_target(
    sealed: &[kinewright_project::review_job::delivery::SealedVersion],
    select: &kinewright_agent::writer_host::NotificationSelect,
) -> Option<SnapshotKey> {
    sealed
        .iter()
        .find(|version| version.key == select.version && version.key_sha256 == select.key_sha256)
        .map(|version| version.key.clone())
}
enum Choice {
    SuccessorSave(Option<PathBuf>),
    Recovery,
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
    Release(PathBuf),
}

/// Every Studio producer uses this capability; raw/stale Core clones are refused
/// inside the actor. No UI producer waits for durable IO.
pub(crate) struct ManualProducerGate {
    actor: kinewright_core::ActorIdentity,
    permit: kinewright_project::operation_actor::ManualPermit,
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "independent attachment and UI lifecycle flags"
)]
pub(crate) struct Ja1Attachment {
    pub(crate) imported_media: Option<kinewright_core::AssetId>,
    pub owner: Ja1EditingSession,
    pub message: String,
    pub(crate) studio_comparison_ready: Option<Box<crate::comparison::SavedPlayback>>,
    pub(crate) studio_ready: Option<Arc<kinewright_project::studio_store::FrozenContext>>,
    pub(crate) studio_versions_ready: Option<Vec<kinewright_project::studio_records::SnapshotKey>>,
    /// JA-1 S6 C4: the sealed versions read when the project opened, for the
    /// ready line.
    pub(crate) studio_sealed_ready:
        Option<Vec<kinewright_project::review_job::delivery::SealedVersion>>,
    /// JA-1 S6 C4 fix 1: a click whose check could not run, and why.
    pub(crate) studio_click_failed_ready:
        Option<(kinewright_agent::writer_host::NotificationSelect, String)>,
    pub(crate) studio_edit_pending: bool,
    pub(crate) studio_editorial_ready: Option<EditorialDetails>,
    pub(crate) studio_error_ready: Option<crate::studio::StudioFailure>,
    pub(crate) studio_review_ready: Option<crate::studio_review::ReviewRefresh>,
    /// JA-1 S6 C2 fix 1: why the last save or stop was refused.
    pub(crate) studio_save_notice_ready: Option<String>,
    /// The scope a failed Current-edit acquisition tried, and whether the
    /// failure is temporary (S3 C11 fu1).
    pub(crate) studio_manual_failed: Option<(
        Option<(u64, kinewright_project::bundle_records::ObjectRef)>,
        bool,
    )>,
    pub(crate) studio_manual_ready: Option<(
        (u64, kinewright_project::bundle_records::ObjectRef),
        Arc<kinewright_media::owned_io::PlaybackInputs>,
    )>,
    choice: Option<Choice>,
    offer: Option<RescueProbe>,
    pub view: Option<PreparedView>,
    points: Vec<RecoverySelection>,
    branches: Vec<(BranchId, Vec<String>)>,
    retained_task_work: Vec<kinewright_project::editing_session::RetainedTaskWork>,
    retained_task_failures: Vec<kinewright_project::editing_session::RetainedWorkFailure>,
    retained_task_branches: Vec<BranchId>,
    candidates: Vec<BranchId>,
    destinations: Vec<(PathBuf, PublicationState)>,
    frozen: bool,
    /// Presentation priority comes from the typed reply, never from guessing its text.
    host_reply_failed: bool,
    pub panel_open: bool,
    retention_lost: bool,
    originating_context: Arc<std::sync::atomic::AtomicBool>,
    snapshot_readers: host_snapshot::SnapshotReaders,
    host: Option<host::HostAttachment>,
    #[cfg(all(test, target_os = "linux"))]
    before_manual_playback: Option<Box<dyn FnOnce() + Send>>,
    #[cfg(all(test, target_os = "linux"))]
    before_host_reply: Option<fn(&mut kinewright_agent::writer_host::HostReply)>,
    /// JA-1 S6 C4 fix 1: edits the click check's real `ListVersions` reply.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) before_sealed_versions: Option<fn(&mut kinewright_agent::writer_host::HostReply)>,
    /// Every click nonce acknowledged, in order.
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) acknowledged: Vec<u64>,
    #[cfg(all(test, target_os = "linux"))]
    pub(crate) fixture_host: Option<kinewright_agent::writer_host::WriterHost>,
    known_agent_effects: std::collections::BTreeSet<PathBuf>,
    save_disclosure: String,
    #[cfg(test)]
    last_selection: Option<ProjectSelectionResult>,
    #[cfg(test)]
    last_save: Option<kinewright_project::bundle::BundleSaveReport>,
    #[cfg(test)]
    last_rescue: Option<kinewright_project::bundle_rescue::RescueOutcome>,
    #[cfg(test)]
    last_retirement: Option<kinewright_project::bundle::BundleSaveReport>,
}
impl Ja1Attachment {
    pub fn open(
        path: &Path,
        pool: &kinewright_project::operation_history::HistoryPool,
    ) -> Result<Self, BundleError> {
        Self::new(Ja1EditingSession::open(path, pool)?)
    }
    pub fn open_document_view(
        path: &Path,
        view: &Core,
        inspection: &kinewright_core::Document,
    ) -> Result<Self, BundleError> {
        Self::new(Ja1EditingSession::open_document_view(
            path, view, inspection,
        )?)
    }
    pub fn new(owner: Ja1EditingSession) -> Result<Self, BundleError> {
        let view = Some(PreparedView::prepare(owner.core())?);
        // An unreadable list shows no ready line; the Versions window reports
        // the damage when the person opens it.
        let sealed = owner.studio_sealed_versions().ok();
        let mut this = Self {
            imported_media: None,
            studio_comparison_ready: None,
            studio_ready: None,
            studio_versions_ready: None,
            studio_sealed_ready: sealed,
            studio_click_failed_ready: None,
            studio_edit_pending: false,
            studio_editorial_ready: None,
            studio_error_ready: None,
            studio_review_ready: None,
            studio_save_notice_ready: None,
            studio_manual_failed: None,
            studio_manual_ready: None,
            owner,
            message: "Studio editing. Saved means a verified durable save.".into(),
            choice: None,
            offer: None,
            view,
            points: vec![],
            branches: vec![],
            retained_task_work: vec![],
            retained_task_failures: vec![],
            retained_task_branches: vec![],
            candidates: vec![],
            destinations: vec![],
            frozen: false,
            host_reply_failed: false,
            panel_open: true,
            retention_lost: false,
            originating_context: Arc::new(std::sync::atomic::AtomicBool::new(true)),
            snapshot_readers: host_snapshot::SnapshotReaders::new()?,
            host: None,
            #[cfg(all(test, target_os = "linux"))]
            before_manual_playback: None,
            #[cfg(all(test, target_os = "linux"))]
            before_host_reply: None,
            #[cfg(all(test, target_os = "linux"))]
            before_sealed_versions: None,
            #[cfg(all(test, target_os = "linux"))]
            acknowledged: Vec::new(),
            #[cfg(all(test, target_os = "linux"))]
            fixture_host: None,
            known_agent_effects: std::collections::BTreeSet::new(),
            save_disclosure: String::new(),
            #[cfg(test)]
            last_selection: None,
            #[cfg(test)]
            last_save: None,
            #[cfg(test)]
            last_rescue: None,
            #[cfg(test)]
            last_retirement: None,
        };
        this.refresh();
        Ok(this)
    }
    fn refresh(&mut self) {
        if self.host.is_some() || self.retention_lost {
            return;
        }
        self.frozen = self.owner.core().attachment_state() != Ok(AttachmentState::Live);
        self.points = self.owner.list_recovery_points().unwrap_or_default();
        self.branches = self
            .owner
            .list_working_branches()
            .unwrap_or_default()
            .into_iter()
            .map(|(id, _, blockers)| (id, blockers))
            .collect();
        let retained = self.owner.retained_task_discovery();
        self.retained_task_work = retained.work;
        self.retained_task_failures = retained.failures;
        self.retained_task_branches = retained.task_branches;
        self.candidates = self.owner.retirement_candidates().unwrap_or_default();
        self.destinations = self.owner.retained_destinations().unwrap_or_default();
    }
    pub fn is_dirty(&self) -> bool {
        if self.manual_edits_pending() {
            return true;
        }
        if self.retention_lost {
            return true;
        }
        if let Some(host) = &self.host {
            let Some(_saved) = &host.status.saved_digest else {
                return true;
            };
            let core = self.owner.core();
            let Ok(change) = core.change_id() else {
                return true;
            };
            // Host status names the exact last durable accepted position. A
            // changed counter is dirty; hashing belongs only to Save/install.
            return host.status.saved_position != Some(change.position);
        }
        self.owner.dirty().unwrap_or(true)
    }

    pub fn project_path(&self) -> Option<PathBuf> {
        if let Some(host) = &self.host {
            return host.status.association.clone();
        }
        self.owner
            .association()
            .map(|association| association.path().to_path_buf())
    }

    pub fn named_io_root(&self) -> Option<PathBuf> {
        if self.host.is_some() {
            return None;
        }
        self.owner.store().ok()?.resolved_root().ok()
    }

    pub fn destination_change(&self) -> Result<(), BundleError> {
        self.require_retention()?;
        if self.manual_edits_pending() {
            return Err(BundleError::Unsettled);
        }
        if let Some(host) = &self.host {
            if let Some(disclosure) = &host.status.destination_change {
                return Err(BundleError::Identity(disclosure.clone()));
            }
            return Ok(());
        }
        self.owner.check_destination_change()
    }
    pub fn close_text(&self) -> String {
        if self.retention_lost {
            return format!(
                "{RETENTION_LOST_TEXT} Closing can discard the only accessible copy of your unsaved work."
            );
        }
        if let Some(host) = &self.host {
            let mut text = host.status.close_disclosure.clone();
            if self.manual_edits_pending() {
                text.push_str(" A hand edit's final value is still waiting to be applied. It is kept only in this window and is not Saved. Cancel keeps this project open so the edit can finish. Discard closes the project and can lose its unsaved work, including this value.");
            }
            if host.pending_count() > 0 && !host.recovery_reopen_required() {
                text.push_str(" Manual edits are still waiting for a durable acknowledgement. Closing can discard this pending work; it is not Saved.");
            }
            return text;
        }
        let mut text = self.owner.close_disclosure().unwrap_or_else(|e| format!("Could not verify this project's state: {e}. Closing can discard work still held only in this session."));
        if !self.destinations.is_empty() {
            text.push_str(" Closing ends retention of the original session, including unknown destinations; it does not prove that they never saved.");
        }
        text
    }
    pub fn read_only(&self) -> bool {
        self.retention_lost
            || self
                .host
                .as_ref()
                .is_some_and(host::HostAttachment::read_only)
            || self.frozen
            || self.choice.is_some()
    }
    #[allow(
        clippy::too_many_lines,
        reason = "one attachment action dispatch and result boundary"
    )]
    pub fn apply(&mut self, action: Action) -> Result<(), BundleError> {
        #[cfg(all(test, target_os = "linux"))]
        if matches!(action, Action::StudioManualPlayback(_))
            && let Some(hook) = self.before_manual_playback.take()
        {
            hook();
        }
        if matches!(action, Action::DismissManualNotice) {
            if let Some(host) = &mut self.host {
                host.edits.dismiss_notice();
            }
            return Ok(());
        }
        self.stop_unaccepted_if_unavailable();
        self.require_retention()?;
        if self.manual_pending_blocks(&action) {
            self.message = crate::manual_edits::PENDING_WORDS.into();
            return Err(BundleError::Unsettled);
        }
        if let Action::ApplyVoiceTake { target, .. } = &action
            && let Err(error) = self.check_voice_take(target)
        {
            self.message = error.to_string();
            return Err(error);
        }
        if let Action::StudioCompare(request) = action {
            self.panel_open = false;
            self.studio_comparison_ready = Some(Box::new(request.load(self)));
            return Ok(());
        }
        self.end_manual_gestures();
        if let Action::StudioReview(review) = action {
            let result = self.studio_review(*review);
            if let Err(error) = &result {
                self.studio_error_ready = Some(crate::studio::StudioFailure::from_bundle(
                    error.to_string(),
                    error,
                ));
            }
            return result;
        }
        match &action {
            Action::StudioManualPlayback(document) => {
                // A failure is reported once, with the scope it tried: an
                // unreported one would be retried every frame (S3 C10). While a
                // host holds the bundle, the inputs come from a host lease on its
                // current edit (S3 C11).
                let scope = self.studio_playback_scope();
                let attempted = scope.as_ref().ok().cloned();
                let inputs = scope.and_then(|scope| {
                    let inputs = if self.host.is_some() {
                        self.studio_current_reader(&scope)?
                            .playback_inputs(Arc::clone(document))?
                    } else {
                        self.owner
                            .store()?
                            .manual_playback_inputs(Arc::clone(document), &scope.1)?
                    };
                    Ok((scope, inputs))
                });
                match inputs {
                    Ok((scope, inputs)) => {
                        self.studio_manual_ready = Some((scope, inputs));
                        self.panel_open = false;
                        return Ok(());
                    }
                    Err(error) => {
                        self.message = format!("Playback input unavailable: {error}");
                        self.studio_error_ready = Some(crate::studio::StudioFailure::from_bundle(
                            self.message.clone(),
                            &error,
                        ));
                        let temporary = matches!(
                            error,
                            BundleError::HistoryChanged
                                | BundleError::Unsettled
                                | BundleError::SaveInProgress
                        );
                        self.studio_manual_failed = Some((attempted, temporary));
                        return Err(error);
                    }
                }
            }
            Action::StudioVersions(version) => {
                self.studio_versions_ready = Some(self.studio_versions()?);
                return self.read_studio_editorial(version.as_ref());
            }
            Action::StudioEditorial(version) => {
                return self.read_studio_editorial(version.as_ref());
            }
            Action::StudioRulebook { decision, version } => {
                let status = if let Some(host) = &self.host {
                    host.client
                        .request(kinewright_agent::writer_host::HostCommand::DecideRulebook {
                            decision: decision.clone(),
                        })
                        .map_err(|e| BundleError::Corrupt(e.to_string()))
                        .and_then(|reply| {
                            reply
                                .error
                                .map_or(Ok(()), |e| Err(BundleError::Corrupt(e.message)))
                        })
                } else {
                    self.owner.decide_rulebook(decision.clone())
                };
                let refresh = self.read_studio_editorial(version.as_ref());
                if let Err(error) = status {
                    self.studio_error_ready = Some(crate::studio::StudioFailure::from_bundle(
                        error.to_string(),
                        &error,
                    ));
                    return Err(error);
                }
                return refresh;
            }
            Action::StudioNotificationSelect(select) => {
                // JA-1 S6 C4 fix 1: a check that could not run keeps the
                // click, unacknowledged, for the person to try again.
                let sealed = match self.notification_versions() {
                    Ok(sealed) => sealed,
                    Err(words) => {
                        self.studio_click_failed_ready = Some((select.clone(), words));
                        return Ok(());
                    }
                };
                // The check ran: acknowledge it, match or not, so the host
                // stops repeating this click.
                self.acknowledge_notification(select.nonce);
                return match notification_target(&sealed, select) {
                    Some(key) => self.apply(Action::StudioSelect(key)),
                    None => Ok(()),
                };
            }
            Action::StudioSelect(key) => match self.studio_context(key) {
                Ok(context) => {
                    self.studio_ready = Some(Arc::new(context));
                    self.panel_open = false;
                    // The review panel follows the selection. A failed read
                    // reports itself; the selection stands.
                    let _ = self.read_studio_editorial(Some(key));
                    return Ok(());
                }
                Err(error) => {
                    self.message = match &error {
                        BundleError::MediaProbeTimedOut { .. } => error.to_string(),
                        _ => format!("Version damaged or unavailable: {error}"),
                    };
                    self.studio_error_ready = Some(crate::studio::StudioFailure::from_bundle(
                        self.message.clone(),
                        &error,
                    ));
                    return Err(error);
                }
            },
            Action::StudioEditCopy(key) => {
                self.studio_edit_pending = false;
                let before = self.owner.core().actor_identity();
                let prior_view = self.view.take();
                let result = self.studio_edit_copy(key);
                self.studio_edit_pending = result.is_ok()
                    && self.view.as_ref().is_some_and(|view| {
                        view.core.actor_identity() != before
                            && serde_json::to_vec(&*view.document).is_ok_and(|bytes| {
                                kinewright_media::sha256_bytes(&bytes) == key.document_hash
                            })
                    });
                if self.view.is_none() && self.owner.core().actor_identity() == before {
                    self.view = prior_view;
                }
                if let Err(error) = &result {
                    self.message = format!(
                        "The copy was not opened. Your selected version remains unchanged. {error}"
                    );
                    self.studio_error_ready = Some(crate::studio::StudioFailure::from_bundle(
                        self.message.clone(),
                        error,
                    ));
                }
                return result;
            }
            _ => {}
        }
        if let Action::ImportMedia(path) = &action
            && self.host.is_some()
            && self.owner.association().is_none()
        {
            let result = self
                .host
                .as_mut()
                .expect("attached host")
                .import_unsaved_media(&mut self.owner, path);
            return match result {
                Ok((id, reply)) => {
                    self.imported_media = Some(id);
                    self.view = Some(PreparedView::prepare(self.owner.core())?);
                    self.accept_host_reply(reply)
                }
                Err(error) => {
                    if self
                        .host
                        .as_ref()
                        .is_some_and(host::HostAttachment::unsaved_import_pending)
                    {
                        self.host_request_failed(&error);
                    } else {
                        self.message = error.to_string();
                    }
                    Err(error)
                }
            };
        }
        if self.host.is_some() {
            let result = self.apply_host(action);
            self.stop_unaccepted_if_unavailable();
            return result;
        }
        let result = self.apply_inner(action);
        if let Err(error) = &result {
            self.message = match error {
                BundleError::RescueMissingOwnedBytes(missing) => format!(
                    "Rescue copy was not saved. Required project data is unavailable from A: {:?}. {} {} items omitted. Your edits remain in this session. Reconnect A or restore these exact objects, then retry. A's save outcome is still unknown. Source media availability is separate.",
                    missing.entries,
                    if missing.dependencies_complete {
                        ""
                    } else {
                        "The dependency list is incomplete."
                    },
                    missing.omitted
                ),
                BundleError::Capacity(_) => format!(
                    "There is not enough room to reopen the proposed project. Your current edit is {}. Remove an eligible working branch, then retry this same selection. {error}",
                    if self.owner.dirty()? {
                        "unchanged"
                    } else {
                        "saved in its working branch"
                    }
                ),
                _ => error.to_string(),
            };
            if self
                .owner
                .core()
                .attachment_state()
                .is_ok_and(|s| s == AttachmentState::Frozen)
            {
                self.message.push_str(" Rescue copy was not saved. Editing remains read-only while A's save or selection is unresolved.");
            }
        }
        self.refresh();
        result
    }
    fn check_voice_take(&self, target: &VoiceTakeTarget) -> Result<(), BundleError> {
        let core = self.owner.core();
        let association = self
            .owner
            .association()
            .filter(|site| site.saved_digest().is_some())
            .ok_or(BundleError::Unsettled)?;
        if self.read_only() || core.attachment_state() != Ok(AttachmentState::Live) {
            return Err(BundleError::Unsettled);
        }
        if core.change_id().map_err(BundleError::Operation)?.revision != target.revision {
            return Err(BundleError::HistoryChanged);
        }
        if let Some(host) = &self.host {
            let gate = host.manual.as_ref().ok_or(BundleError::Unsettled)?;
            if host.pending_foreground()
                || host.status.association.as_deref() != Some(association.path())
                || host.status.project_id.is_none()
                || host.status.saved_digest.is_none()
                || !host.status.retention_proven
                || host.status.unresolved
                || host.status.prepared_selection
                || gate.actor != core.actor_identity()
                || !gate.permit.is_current().map_err(BundleError::Operation)?
            {
                return Err(BundleError::Unsettled);
            }
        }
        Ok(())
    }

    fn require_retention(&self) -> Result<(), BundleError> {
        if self.retention_lost {
            return Err(BundleError::Identity(RETENTION_LOST_TEXT.into()));
        }
        Ok(())
    }

    pub fn operation_panicked(&mut self) {
        // The catch surrounds the borrowed operation: unwind cannot drop this owner.
        let _ = self.owner.host_lost();
        self.retention_lost = true;
        self.host_reply_failed = true;
        self.frozen = true;
        self.choice = None;
        self.message = RETENTION_LOST_TEXT.into();
        self.panel_open = true;
        self.stop_unaccepted_if_unavailable();
    }

    pub fn launch_host(
        &mut self,
        project: String,
        roots: kinewright_agent::writer_host::SessionRoots,
    ) -> Result<(), BundleError> {
        self.launch_host_at(&host::executable(), project, roots)
    }

    fn launch_host_at(
        &mut self,
        executable: &Path,
        project: String,
        roots: kinewright_agent::writer_host::SessionRoots,
    ) -> Result<(), BundleError> {
        self.require_retention()?;
        if self.host.is_some() {
            return Ok(());
        }
        let result = host::HostAttachment::launch(
            &mut self.owner,
            executable,
            project,
            roots,
            Arc::downgrade(&self.originating_context),
        );
        match result {
            Ok(mut host) => {
                if !host.unknown_operation {
                    let cut = self.owner.freeze_host_cut()?;
                    self.owner.complete_host_cut(&cut, None, None)?;
                    host.cut = None;
                }
                self.message.clone_from(&host.status.message);
                self.host = Some(host);
                self.view = Some(PreparedView::prepare(self.owner.core())?);
                self.start_host_manual()
            }
            Err(error) => {
                if self.owner.host_retention_lost() {
                    self.operation_panicked();
                } else {
                    self.frozen = self.owner.core().attachment_state() != Ok(AttachmentState::Live);
                    self.message =
                        "Host attachment did not start. Local editing and Save remain available. "
                            .into();
                }
                self.message.push_str(&error.to_string());
                Err(error)
            }
        }
    }

    fn start_host_manual(&mut self) -> Result<(), BundleError> {
        let host = self.host.as_mut().expect("attached host");
        if host.unknown_operation {
            self.frozen = true;
            self.panel_open = true;
            return Ok(());
        }
        let outcome = host.start_manual(&mut self.owner);
        let view = match outcome {
            Ok(view) => view,
            Err(error) => {
                self.host_reply_failed = true;
                if self
                    .host
                    .as_ref()
                    .is_some_and(|host| host.unknown_operation || host.pending_foreground())
                {
                    self.host_request_failed(&error);
                } else {
                    self.frozen = self.owner.core().attachment_state() != Ok(AttachmentState::Live);
                    self.message = error.to_string();
                }
                return Err(error);
            }
        };
        let host = self.host.as_mut().expect("attached host");
        if let Some(view) = view {
            self.view = Some(view);
            host.complete_switch_handoff();
        }
        self.frozen = self.owner.core().attachment_state() != Ok(AttachmentState::Live);
        self.message = manual_status_message(&self.message, host.manual.is_some());
        Ok(())
    }

    pub fn manual_save_required(&self) -> bool {
        !self.retention_lost
            && self
                .host
                .as_ref()
                .is_some_and(host::HostAttachment::manual_save_required)
    }

    pub fn manual_refusal_reason(&self) -> &str {
        if self.retention_lost {
            RETENTION_LOST_TEXT
        } else if self
            .host
            .as_ref()
            .is_some_and(host::HostAttachment::recovery_reopen_required)
        {
            RECOVERY_REOPEN_TEXT
        } else if self.manual_save_required() {
            MANUAL_SAVE_REQUIRED_TEXT
        } else {
            "Editing is read-only while the save or recovery choice is resolved."
        }
    }

    #[cfg(test)]
    pub fn send_manual(
        &mut self,
        command: Command,
    ) -> Result<(), crate::manual_edits::ManualSendError> {
        self.send_manual_value(
            command,
            None,
            &mut crate::manual_edits::LocalHistory::default(),
        )
    }

    pub(crate) fn send_manual_value(
        &mut self,
        command: Command,
        unchanged_at: Option<kinewright_core::TimelineRevision>,
        local: &mut crate::manual_edits::LocalHistory,
    ) -> Result<(), crate::manual_edits::ManualSendError> {
        if let Some(host) = self.host.as_mut()
            && let Some(gate) = host.manual.as_ref()
        {
            if let Some(revision) = unchanged_at {
                host.edits
                    .submit_value(command, Some(revision), &gate.permit)
            } else {
                host.edits.submit(command, &gate.permit)
            }
        } else {
            local.send(self.owner.core(), command, unchanged_at.is_some())
        }
    }
    pub(crate) fn desired_solid_color(
        &self,
        clip: kinewright_core::ClipId,
    ) -> Option<kinewright_core::SolidColor> {
        self.host
            .as_ref()
            .and_then(|host| host.edits.desired_solid_color(clip))
    }
    pub(crate) fn history_pending(&self) -> bool {
        self.host
            .as_ref()
            .is_some_and(|host| host.edits.history_pending())
    }
    pub(crate) fn manual_edits_pending(&self) -> bool {
        self.host.as_ref().is_some_and(|host| host.edits.pending())
    }
    pub(crate) fn manual_pending_blocks(&self, action: &Action) -> bool {
        !self.read_only() && action.waits_for_manual_values() && self.manual_edits_pending()
    }
    pub(crate) fn manual_edit_message(&self) -> Option<&str> {
        let edits = &self.host.as_ref()?.edits;
        if let Some(notice) = edits.notice() {
            Some(notice)
        } else if self.read_only() || self.host_reply_failed {
            None
        } else {
            edits.message()
        }
    }
    pub(crate) fn manual_edit_status(&self) -> Option<String> {
        if self.host_reply_failed && self.host.is_some() && self.manual_edit_message().is_none() {
            return Some(self.message.clone());
        }
        let message = self.manual_edit_message()?;
        Some(if self.read_only() || self.host_reply_failed {
            format!("{} {message}", self.message)
        } else {
            message.into()
        })
    }
    pub(crate) fn manual_persistent_status(&self) -> Option<String> {
        let host = self.host.as_ref()?;
        if host.recovery_reopen_required() {
            return Some(RECOVERY_REOPEN_TEXT.into());
        }
        if self.host_reply_failed || host.edits.notice().is_some() {
            self.manual_edit_status()
        } else {
            None
        }
    }
    fn stop_unaccepted_if_unavailable(&mut self) {
        if self.read_only()
            && let Some(host) = &mut self.host
        {
            host.edits.abandon_unaccepted();
        }
    }
    pub(crate) fn end_manual_gestures(&mut self) {
        if let Some(host) = &mut self.host {
            host.edits.end_gestures();
        }
    }
    #[cfg(test)]
    pub(crate) fn settle_manual_for_test(&mut self) {
        self.end_manual_gestures();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        while self.manual_edits_pending() {
            let host = self.host.as_mut().unwrap();
            host.edits.collect_ready();
            host.edits.start_next(&host.manual.as_ref().unwrap().permit);
            assert!(
                std::time::Instant::now() < deadline,
                "MANUAL_ACCEPTANCE_BOUND"
            );
            std::thread::yield_now();
        }
    }
    #[cfg(test)]
    pub(crate) fn manual_pending_for_test(
        &self,
    ) -> Result<Vec<kinewright_project::operation_protocol::EncodedMessage>, String> {
        self.host
            .as_ref()
            .and_then(|h| h.manual.as_ref())
            .ok_or("manual permit missing")?
            .permit
            .pending()
            .map_err(|e| e.to_string())
    }
    /// The saved checkpoint Current-edit mappings are made on: the host's,
    /// from its status, or this session's own (S3 C11 fu1).
    pub(crate) fn studio_map_checkpoint(
        &self,
    ) -> Option<kinewright_project::bundle_records::ObjectRef> {
        match &self.host {
            Some(host) => host.status.manual_checkpoint.clone(),
            None => self.owner.manual_checkpoint_ref().ok(),
        }
    }
    /// The owner epoch and inputs Current-edit playback reads. While a host
    /// holds the bundle, only its status names them; a change renews the lease.
    pub(crate) fn studio_playback_scope(
        &self,
    ) -> Result<(u64, kinewright_project::bundle_records::ObjectRef), BundleError> {
        match &self.host {
            Some(host) => host
                .status
                .playback_scope
                .clone()
                .ok_or(BundleError::Unsettled),
            None => Ok((
                self.owner.store()?.owner_epoch(),
                self.owner.current_inputs_ref().clone(),
            )),
        }
    }
    pub(crate) fn studio_current_reader(
        &self,
        scope: &(u64, kinewright_project::bundle_records::ObjectRef),
    ) -> Result<kinewright_project::store::snapshot_reader::CurrentEditReader, BundleError> {
        let host = self.host.as_ref().ok_or(BundleError::HistoryChanged)?;
        let path = self.project_path().ok_or(BundleError::HistoryChanged)?;
        self.snapshot_readers.open_current(
            &host.client,
            &path,
            Arc::downgrade(&self.originating_context),
            scope,
        )
    }
    pub(crate) fn studio_versions(
        &self,
    ) -> Result<Vec<kinewright_project::studio_records::SnapshotKey>, BundleError> {
        if let Some(host) = &self.host {
            let reply = host
                .client
                .request(kinewright_agent::writer_host::HostCommand::ListVersions)
                .map_err(|e| BundleError::Corrupt(e.to_string()))?;
            if let Some(error) = reply.error {
                return Err(BundleError::Corrupt(error.message));
            }
            return Ok(reply.versions);
        }
        self.owner.studio_versions()
    }
    /// JA-1 S6 C4: every sealed version with its outcome, for the
    /// notification click check, or the words for why it could not be read.
    /// Like every Studio control it waits for the heartbeat and asks a busy
    /// host once more (fix 1).
    fn notification_versions(
        &mut self,
    ) -> Result<Vec<kinewright_project::review_job::delivery::SealedVersion>, String> {
        let Some(host) = self.host.as_mut() else {
            return self
                .owner
                .studio_sealed_versions()
                .map_err(|e| e.to_string());
        };
        let mut reply =
            match host.studio_request(&kinewright_agent::writer_host::HostCommand::ListVersions) {
                Ok(reply) => reply,
                Err(kinewright_agent::writer_host::HostError::Refused(refusal)) => {
                    return Err(host::refusal_words(&refusal));
                }
                Err(error) => return Err(error.to_string()),
            };
        #[cfg(all(test, target_os = "linux"))]
        if let Some(hook) = self.before_sealed_versions {
            hook(&mut reply);
        }
        match reply.error.take() {
            Some(refusal) => Err(host::refusal_words(&refusal)),
            None => Ok(reply.sealed_versions),
        }
    }
    /// JA-1 S6 C4: the click the attached host reported, once.
    pub(crate) fn take_notification_click(
        &mut self,
    ) -> Option<kinewright_agent::writer_host::NotificationSelect> {
        self.host.as_mut()?.take_notification_click()
    }
    /// Tell the host this click was handled. A lost acknowledgement only
    /// repeats the click, which the nonce already ignores.
    fn acknowledge_notification(&mut self, nonce: u64) {
        #[cfg(all(test, target_os = "linux"))]
        self.acknowledged.push(nonce);
        if let Some(host) = self.host.as_mut() {
            let _ = host.studio_request(&kinewright_agent::writer_host::HostCommand::Review(
                kinewright_project::review_job::ReviewControl::AcknowledgeNotification { nonce },
            ));
        }
    }
    fn studio_review(
        &mut self,
        review: crate::studio_review::ReviewAction,
    ) -> Result<(), BundleError> {
        let crate::studio_review::ReviewAction { control, version } = review;
        let Some(host) = self.host.as_mut() else {
            // Refresh with no host: show the stored review and say why
            // nothing is running.
            if matches!(
                control,
                kinewright_project::review_job::ReviewControl::Status
            ) {
                self.message = crate::studio_review::NO_HOST_REFRESH.into();
                self.studio_review_ready = Some(crate::studio_review::ReviewRefresh(None));
                return self.read_studio_editorial(version.as_ref());
            }
            return Err(BundleError::Identity(
                "Output review requires a saved project attached to the writer host.".into(),
            ));
        };
        // A save's refusal is the person's to read in the save line, in the
        // host's own words; it says nothing about the project's health.
        let saving = matches!(
            control,
            kinewright_project::review_job::ReviewControl::SaveSealed { .. }
                | kinewright_project::review_job::ReviewControl::StopSave
        );
        let refusal = match host
            .studio_request(&kinewright_agent::writer_host::HostCommand::Review(control))
        {
            Ok(reply) => match reply.error {
                None => Ok(reply),
                Some(refusal) => Err(refusal),
            },
            Err(kinewright_agent::writer_host::HostError::Refused(refusal)) => Err(refusal),
            Err(error) => return Err(BundleError::Corrupt(error.to_string())),
        };
        let reply = match refusal {
            Ok(reply) => reply,
            Err(refusal) if saving => {
                self.studio_save_notice_ready = Some(host::refusal_words(&refusal));
                return Ok(());
            }
            Err(refusal) => return Err(BundleError::Corrupt(refusal.message)),
        };
        self.studio_review_ready = Some(crate::studio_review::ReviewRefresh(reply.review));
        // A Refresh or a seal can bring a new receipt: reload the selected
        // version's details so its label shows.
        if let Some(version) = version {
            return self.read_studio_editorial(Some(&version));
        }
        Ok(())
    }

    /// JA-1 S6 C2: what the host last reported about a sealed-cut save.
    pub(crate) fn sealed_save_status(
        &self,
    ) -> Option<kinewright_project::review_job::delivery::SealedSaveStatus> {
        self.host.as_ref()?.status.sealed_save.clone()
    }

    fn read_studio_editorial(&mut self, version: Option<&SnapshotKey>) -> Result<(), BundleError> {
        let result = self.studio_editorial(version);
        match result {
            Ok(details) => {
                self.studio_editorial_ready = Some(details);
                Ok(())
            }
            Err(error) => {
                self.studio_error_ready = Some(crate::studio::StudioFailure::from_bundle(
                    error.to_string(),
                    &error,
                ));
                Err(error)
            }
        }
    }

    fn studio_editorial(
        &self,
        version: Option<&SnapshotKey>,
    ) -> Result<EditorialDetails, BundleError> {
        if let Some(host) = &self.host {
            let reply = host
                .client
                .request(kinewright_agent::writer_host::HostCommand::ReadEditorial {
                    version: version.cloned(),
                })
                .map_err(|e| BundleError::Corrupt(e.to_string()))?;
            if let Some(error) = reply.error {
                return Err(BundleError::Corrupt(error.message));
            }
            return Ok(EditorialDetails {
                project: reply.status.project_id.ok_or(BundleError::HistoryChanged)?,
                version: version.cloned(),
                audit: reply.editorial_audit,
                proposal: reply.rulebook_proposal,
                annotations: reply.review_annotations,
                receipt: reply.review_receipt,
            });
        }
        let audit = version
            .map(|key| self.owner.editorial_audit(key))
            .transpose()?
            .flatten()
            .map(|audit| (*audit).clone());
        let proposal = self
            .owner
            .rulebook_proposal()?
            .map(|(reference, proposal)| (reference, (*proposal).clone()));
        Ok(EditorialDetails {
            project: self.owner.project_id()?,
            version: version.cloned(),
            audit,
            proposal,
            annotations: version
                .map(|key| self.owner.review_annotations(key))
                .transpose()?
                .flatten(),
            // JA-1 S6 C2: the receipt of the profile Studio labels.
            receipt: version
                .map(|key| self.owner.review_receipts(key))
                .transpose()?
                .and_then(|receipts| {
                    kinewright_project::review_job::delivery::receipt_for_profile(
                        receipts,
                        kinewright_core::output_review::CoverageProfileId::OutputReviewV1,
                    )
                }),
        })
    }

    pub(crate) fn studio_project_id(
        &self,
    ) -> Result<kinewright_project::bundle_records::ProjectId, BundleError> {
        // One source: while a host holds the bundle, only its authenticated
        // status names the project, refreshed by every reply. First Save, Save
        // As and rescue change it there; a launch-time copy would file B's
        // notes under A (S3 C7 fix 1).
        match &self.host {
            Some(host) => host.status.project_id.clone().ok_or(BundleError::Unsettled),
            None => self.owner.project_id(),
        }
    }
    pub(crate) fn studio_context(
        &self,
        key: &kinewright_project::studio_records::SnapshotKey,
    ) -> Result<kinewright_project::studio_store::FrozenContext, BundleError> {
        if self.host.is_some() {
            return self.studio_snapshot_reader(key)?.frozen_context();
        }
        self.owner.frozen_context(key)
    }
    pub(crate) fn studio_snapshot_reader(
        &self,
        key: &kinewright_project::studio_records::SnapshotKey,
    ) -> Result<kinewright_project::store::snapshot_reader::HostSnapshotReader, BundleError> {
        let host = self.host.as_ref().ok_or(BundleError::HistoryChanged)?;
        let path = self.project_path().ok_or(BundleError::HistoryChanged)?;
        self.snapshot_readers.open(
            &host.client,
            &path,
            Arc::downgrade(&self.originating_context),
            key,
        )
    }
    /// The occurrence lineage of one published version, read-only.
    pub(crate) fn studio_lineage(
        &self,
        key: &kinewright_project::studio_records::SnapshotKey,
    ) -> Result<kinewright_project::operation_history::OwnerBoundary, BundleError> {
        if self.host.is_none() {
            return crate::studio_feedback::FeedbackPort::lineage(&self.owner, key);
        }
        let history = self
            .studio_snapshot_reader(key)?
            .owner_history(self.owner.core().history_pool())?;
        let depth = history.history().undo().len();
        history.into_boundary(depth).map_err(BundleError::from)
    }
    pub(crate) fn studio_edit_copy(
        &mut self,
        key: &kinewright_project::studio_records::SnapshotKey,
    ) -> Result<(), BundleError> {
        let context = self.studio_context(key)?;
        let descriptor = &context.snapshot.descriptor;
        let checkpoint = if self.host.is_some() {
            self.studio_snapshot_reader(key)?
                .read_record::<kinewright_project::bundle_records::BranchCheckpoint>(
                    &descriptor.checkpoint_ref,
                )?
        } else {
            self.owner
                .store()?
                .read_record::<kinewright_project::bundle_records::BranchCheckpoint>(
                    &descriptor.checkpoint_ref,
                )?
        };
        self.apply(Action::PreviewRecovery(RecoverySelection::Checkpoint {
            root: descriptor.checkpoint_ref.clone(),
            branch: checkpoint.branch_id.clone(),
        }))?;
        self.apply(Action::OpenRecovery)
    }

    pub fn host_client(&self) -> Option<kinewright_agent::writer_host::HostClient> {
        if self.retention_lost {
            return None;
        }
        self.host.as_ref().map(|host| host.client.clone())
    }

    pub fn host_attached(&self) -> bool {
        self.host.is_some()
    }

    pub fn host_managed(&self) -> bool {
        self.host.is_some() || self.retention_lost
    }

    fn apply_host(&mut self, action: Action) -> Result<(), BundleError> {
        if matches!(action, Action::Retry)
            && self
                .host
                .as_ref()
                .is_some_and(host::HostAttachment::needs_manual_recovery)
        {
            if let Err(error) = self
                .host
                .as_mut()
                .expect("attached host")
                .begin_manual_recovery(&mut self.owner)
            {
                self.host_request_failed(&error);
                return Err(error);
            }
            self.frozen = true;
            self.message = "Editing is read-only while accepted history is recovered.".into();
            return Ok(());
        }
        let result = self
            .host
            .as_mut()
            .expect("attached host")
            .request(action, &mut self.owner);
        let known_refusal = result.as_ref().is_ok_and(|reply| reply.error.is_some());
        let result = result.and_then(|mut reply| {
            #[cfg(all(test, target_os = "linux"))]
            if let Some(hook) = self.before_host_reply.take() {
                hook(&mut reply);
            }
            self.host
                .as_ref()
                .expect("attached host")
                .confirm_voice_take(&mut reply)?;
            self.accept_host_reply(reply)?;
            self.start_host_manual()
        });
        match result {
            Ok(()) => Ok(()),
            Err(error) => {
                let manual_refusal = match &error {
                    BundleError::CoreMutationRefused(reason)
                        if matches!(
                            reason,
                            kinewright_core::CoreMutationRefusal::ManualBackpressure
                                | kinewright_core::CoreMutationRefusal::ManualInputRequired
                                | kinewright_core::CoreMutationRefusal::ManualHistoryCapacity
                        ) && self.host.as_ref().is_some_and(|host| !host.read_only()) =>
                    {
                        Some(*reason)
                    }
                    _ => None,
                };
                if let Some(reason) = manual_refusal {
                    // The hand-off is installed and Core definitively refused the edit.
                    self.host_reply_failed = false;
                    self.message = reason.to_string();
                    self.host
                        .as_mut()
                        .expect("attached host")
                        .edits
                        .record_refusal(reason);
                } else {
                    self.host_reply_failed = true;
                    if !known_refusal {
                        self.host_request_failed(&error);
                    }
                }
                Err(error)
            }
        }
    }

    fn host_request_failed(&mut self, error: &BundleError) {
        self.host_reply_failed = true;
        let host = self.host.as_mut().expect("attached host");
        if host.confirmed_lost() || self.owner.host_retention_lost() {
            self.operation_panicked();
            return;
        }
        // A transport error does not prove loss of the retained owner. Preserve
        // the original manual queue and switch envelope for receipt reconciliation.
        let Ok(cut) = self.owner.recapture_host_recovery_cut() else {
            self.operation_panicked();
            return;
        };
        host.cut = Some(cut);
        host.unknown_operation = true;
        host.status.frozen = true;
        host.edits.abandon_unaccepted();
        self.frozen = true;
        self.panel_open = true;
        self.message = if host.recovery_reopen_required() {
            RECOVERY_REOPEN_TEXT.into()
        } else {
            format!(
                "The host reply was not confirmed. Your edits remain here, read-only. Retry to reconcile the original request. {error}"
            )
        };
    }

    #[allow(
        clippy::too_many_lines,
        reason = "The one reply transition keeps actor, publisher and source-retention decisions together"
    )]
    fn accept_host_reply(
        &mut self,
        mut reply: kinewright_agent::writer_host::HostReply,
    ) -> Result<(), BundleError> {
        self.host_reply_failed = reply.error.is_some();
        if !reply.status.retention_proven
            || reply
                .error
                .as_ref()
                .is_some_and(|error| error.code == "retention_lost")
        {
            self.operation_panicked();
            return Err(BundleError::Identity(RETENTION_LOST_TEXT.into()));
        }
        let host = self.host.as_mut().expect("attached host");
        let voice_batch = host.voice_take_batch(&reply, &self.owner)?;
        if reply.unsaved_inputs_refreshed && reply.error.is_none() {
            self.imported_media = host.accept_unsaved_inputs()?;
        }
        if let Some(asset) = reply.owned_media.take() {
            let media_edit = reply.owned_media_edit.take();
            let is_voice = voice_batch.is_some();
            let is_import = !is_voice && media_edit.is_none();
            if reply.error.is_some() || host.unknown_operation {
                return Err(BundleError::HistoryChanged);
            }
            let cut = host.cut.as_ref().ok_or(BundleError::HistoryChanged)?;
            let lease = reply
                .manual_lease
                .take()
                .ok_or(BundleError::HistoryChanged)?;
            let inputs = reply
                .manual_inputs
                .take()
                .ok_or(BundleError::HistoryChanged)?;
            let digest = lease.snapshot.to_string();
            let endpoint = self.owner.manual_recovery_endpoint(cut, vec![])?;
            let permit = endpoint.finish(lease, inputs, Arc::clone(&self.originating_context))?;
            self.owner.finish_host_manual_recovery(&digest)?;
            host.manual = Some(ManualProducerGate {
                actor: self.owner.core().actor_identity(),
                permit,
            });
            host.cut = None;
            host.accept_status(reply.status);
            self.frozen = false;
            host.edits.dismiss_notice();
            // This authority-installation step already runs on the action worker. Its fresh
            // permit has no pending prefix: confirm the local installation before announcing it.
            let command = if let Some(batch) = voice_batch {
                host.complete_voice_take();
                batch
            } else {
                Command::Do(
                    media_edit.unwrap_or_else(|| kinewright_core::Operation::AddAsset {
                        asset: asset.clone(),
                    }),
                )
            };
            let event = host
                .manual
                .as_ref()
                .ok_or(BundleError::HistoryChanged)?
                .permit
                .request(command)
                .map_err(BundleError::from)?;
            match event {
                Event::DocumentChanged { .. } => {}
                Event::MutationRefused { reason, .. } => {
                    return Err(BundleError::CoreMutationRefused(reason));
                }
                _ => return Err(BundleError::HistoryChanged),
            }
            if is_import {
                self.imported_media = Some(asset.id);
            }
            self.message = if is_voice {
                "Voice take applied. Saving is pending.".into()
            } else if is_import {
                format!("Imported {}. Saving is pending.", asset.name)
            } else {
                "Colour interpretation changed. Saving is pending.".into()
            };
            return Ok(());
        }
        if let Some(committed) = &reply.switch_attachment {
            if reply.error.is_some()
                && host
                    .cut
                    .as_ref()
                    .is_some_and(|cut| committed.history.identity() != cut.identity())
            {
                self.frozen = true;
                return Err(BundleError::HistoryChanged);
            }
            let (confirmed, view) = host.restore_switch(&mut self.owner, committed)?;
            self.owner.set_host_association(
                confirmed
                    .status
                    .association
                    .as_deref()
                    .ok_or(BundleError::HistoryChanged)?,
                &committed.current.history_digest.to_string(),
            )?;
            self.view = Some(view);
            self.message.clone_from(&confirmed.status.message);
            self.frozen = confirmed.status.frozen;
            host.complete_switch_handoff();
            host.accept_status(confirmed.status);
            if let Some(error) = reply.error {
                return Err(BundleError::Identity(error.to_string()));
            }
            return Ok(());
        }
        host.accept_manual_ack(&reply, &self.owner)?;
        self.message = reply.error.as_ref().map_or_else(
            || reply.status.message.clone(),
            |error| error.message.clone(),
        );
        if reply.manual_unattempted.is_some() {
            self.message
                .push_str(" Retry to resend the retained hand edits.");
        }
        let manual_failed = reply
            .error
            .as_ref()
            .is_some_and(|error| error.code == "manual_lease" || host.pending_count() > 0);
        if manual_failed && host.cut.is_none() {
            host.cut = Some(self.owner.freeze_host_cut()?);
        }
        // A bootstrap cut stays frozen through Status/Retry, including errors.
        // Only a successful foreground publication can establish its manual base.
        let can_resume = !host.unknown_operation
            && !manual_failed
            && !reply.status.frozen
            && reply.status.choice.is_none()
            && (host.manual.is_some() || (reply.error.is_none() && reply.saved.is_some()));
        if reply.activation.is_some() && (!can_resume || host.cut.is_none()) {
            self.operation_panicked();
            return Err(BundleError::Identity(
                "Host activation arrived outside its frozen foreground cut.".into(),
            ));
        }
        if can_resume && let Some(cut) = &host.cut {
            let digest = reply
                .saved
                .as_ref()
                .map(|report| report.history_sha256.as_str());
            if reply
                .history
                .as_ref()
                .is_some_and(|history| history.identity() != cut.identity())
                && digest.is_none()
            {
                self.operation_panicked();
                return Err(BundleError::Identity("The host did not return the publisher's exact history identity. Saving and rescue remain paused.".into()));
            }
            if let Some(activation) = &reply.activation {
                let Some(digest) = digest.filter(|digest| *digest == activation.history_sha256)
                else {
                    self.operation_panicked();
                    return Err(BundleError::Identity(
                        "Host activation differs from its publisher's report.".into(),
                    ));
                };
                let Some(history) = reply.history else {
                    self.operation_panicked();
                    return Err(BundleError::HistoryBarrierInvariant);
                };
                let kind = match &activation.kind {
                    kinewright_agent::writer_host::HostActivationKind::Rescue => {
                        kinewright_project::editing_session::HostActivationKind::Rescue
                    }
                    kinewright_agent::writer_host::HostActivationKind::Recovery => {
                        kinewright_project::editing_session::HostActivationKind::Recovery
                    }
                };
                let mut prepared = None;
                let result = self
                    .owner
                    .activate_host_cut(cut, history, digest, kind, |core| {
                        prepared = Some(PreparedView::prepare(core)?);
                        Ok(())
                    });
                if let Err(error) = result {
                    self.operation_panicked();
                    return Err(error);
                }
                self.view = prepared;
            } else {
                if let Err(error) = self.owner.complete_host_cut(cut, reply.history, digest) {
                    self.operation_panicked();
                    return Err(error);
                }
                self.view = Some(PreparedView::prepare(self.owner.core())?);
            }
            host.cut = None;
            if let Some(saved) = &reply.saved {
                self.owner.set_host_association(
                    reply.status.association.as_deref().unwrap_or(&saved.path),
                    &saved.history_sha256,
                )?;
            }
        }
        self.frozen = reply.status.frozen
            || self.owner.core().attachment_state() != Ok(AttachmentState::Live);
        host.accept_status(reply.status);
        if host.recovery_reopen_required() {
            self.frozen = true;
            self.message = RECOVERY_REOPEN_TEXT.into();
        } else if host.unknown_operation {
            self.frozen = true;
            self.message = "The host reply was not confirmed. Your edits remain here, read-only. Retry to reconcile the original request.".into();
        } else {
            self.message = manual_status_message(&self.message, !self.manual_save_required());
        }
        if let Some(error) = reply.error {
            return Err(BundleError::Identity(error.to_string()));
        }
        Ok(())
    }

    pub fn poll_host(&mut self) -> bool {
        self.stop_unaccepted_if_unavailable();
        if self.retention_lost || self.host.is_none() {
            return false;
        }
        let result = self
            .host
            .as_mut()
            .expect("attached host")
            .poll(&mut self.owner);
        let changed = match result {
            Ok(Some(reply)) => {
                let _ = self
                    .accept_host_reply(reply)
                    .and_then(|()| self.start_host_manual());
                true
            }
            Ok(None) => false,
            Err(error) => {
                self.host_request_failed(&error);
                if self.retention_lost {
                    return true;
                }
                let recovery = self
                    .host
                    .as_mut()
                    .expect("attached host")
                    .begin_manual_recovery(&mut self.owner);
                self.frozen = true;
                self.message = "Editing is read-only while the writer host and accepted history are recovered.".into();
                if let Err(cause) = recovery {
                    self.message = format!("Recovery remains paused: {error}; {cause}");
                }
                true
            }
        };
        self.stop_unaccepted_if_unavailable();
        if let Some(host) = &mut self.host
            && !host.read_only()
            && let Some(gate) = &host.manual
        {
            host.edits.start_next(&gate.permit);
        }
        changed
    }

    /// Finish source persistence and request Shutdown without joining native owners.
    pub(crate) fn request_close(&mut self) -> bool {
        if let Some(host) = &mut self.host {
            if host.recovery_running() {
                let _ = host.poll(&mut self.owner);
                if host.recovery_running() {
                    self.message = "Recovery is stopping. The originating source remains retained until its worker retires.".into();
                    return false;
                }
            }
            if !host.request_close() {
                self.message = "The host is checking continuation readiness. This attachment and its source stay here until detach is confirmed.".into();
                return false;
            }
        }
        self.snapshot_readers.revoke_all();
        self.originating_context
            .store(false, std::sync::atomic::Ordering::Release);
        self.retention_lost = true;
        self.frozen = true;
        let _ = self.owner.host_lost();
        match self.owner.close_originating_source() {
            Ok(true) => true,
            Ok(false) => {
                self.message = "This editing context is closed to new work. Its source readers are still retiring; the same retained data and charges stay here. Close again after they finish.".into();
                false
            }
            Err(error) => {
                self.message = format!(
                    "Source cleanup is still pending: {error}. This editing context keeps its retained owner and charges. Retry Close to finish cleanup."
                );
                false
            }
        }
    }

    pub fn close(&mut self) -> bool {
        if !self.request_close() {
            return false;
        }
        self.host.as_mut().is_none_or(host::HostAttachment::close)
    }
    pub(crate) fn retire_closed_history(&self) -> Result<(), BundleError> {
        self.owner.retire_closed_history()
    }
    pub(crate) fn continuation_pending(&self) -> bool {
        self.host
            .as_ref()
            .is_some_and(host::HostAttachment::continuation_pending)
    }
    #[allow(
        dead_code,
        reason = "C6 wires these controls into Studio; the hook uses the existing completed-work poll"
    )]
    pub(crate) fn request_orchestration(
        &mut self,
        command: kinewright_agent::writer_host::HostCommand,
    ) -> Result<(), BundleError> {
        self.host
            .as_mut()
            .ok_or(BundleError::HistoryChanged)?
            .request_hook(command)
    }
    #[allow(dead_code, reason = "C6 consumes run, issuer and attention replies")]
    pub(crate) fn take_orchestration_reply(
        &mut self,
    ) -> Option<kinewright_agent::writer_host::HostReply> {
        self.host.as_mut()?.take_hook_reply()
    }
    #[allow(
        dead_code,
        reason = "C6 owns the continuation UI and retains the issuer before the project view is dropped"
    )]
    pub(crate) fn continuation_issuer(&self) -> Option<kinewright_agent::writer_host::HostIssuer> {
        self.host.as_ref()?.continuation_issuer()
    }

    #[allow(clippy::too_many_lines)]
    fn apply_inner(&mut self, action: Action) -> Result<(), BundleError> {
        match action {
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
                self.owner.apply_voice_take(&target, &wav)?;
                self.view = Some(PreparedView::prepare(self.owner.core())?);
                self.message = "Voice take applied.".into();
            }
            Action::ChangeMediaInterpretation(operation) => {
                let kinewright_core::Operation::SetAssetColorDescription { asset: id, .. } =
                    operation.as_ref()
                else {
                    return Err(BundleError::Unsupported(
                        "media interpretation operation".into(),
                    ));
                };
                let document = self
                    .owner
                    .core()
                    .export_history()
                    .map_err(|_| BundleError::HistoryChanged)?;
                let mut document = Arc::clone(&document.history().document);
                let document = std::sync::Arc::make_mut(&mut document);
                operation
                    .apply(document)
                    .map_err(|error| BundleError::Corrupt(error.to_string()))?;
                let asset = document
                    .media_pool
                    .iter()
                    .find(|asset| asset.id == *id)
                    .ok_or(BundleError::HistoryChanged)?;
                self.owner.apply_owned_media_interpretation(asset)?;
                self.view = Some(PreparedView::prepare(self.owner.core())?);
                self.message = "Colour interpretation changed.".into();
            }
            Action::ImportMedia(path) => {
                let (asset, _) = self.owner.import_owned_media(&path)?;
                self.imported_media = Some(asset.id);
                self.view = Some(PreparedView::prepare(self.owner.core())?);
                self.message = format!("Imported {}.", asset.name);
            }
            Action::Save => {
                if self
                    .owner
                    .association()
                    .is_some_and(|a| self.known_agent_effects.contains(a.path()))
                {
                    self.message = "A contains the agent command's effect as of its proven save; your current edits are unchanged. Saving this current edit is a separate successor save and omits that effect. Confirm this choice before saving.".into();
                    self.choice = Some(Choice::SuccessorSave(None));
                    return Ok(());
                }
                self.apply_inner(Action::ConfirmSuccessorSave)?;
            }
            Action::ConfirmSuccessorSave => {
                let destination = match self.choice.take() {
                    Some(Choice::SuccessorSave(path)) => path,
                    choice => {
                        self.choice = choice;
                        None
                    }
                };
                let report = self.owner.save_active()?;
                self.message = format!("Saved {}.", report.path.display());
                self.known_agent_effects.remove(&report.path);
                self.choice = None;
                #[cfg(test)]
                {
                    self.last_save = Some(report);
                }
                if let Some(path) = destination {
                    self.apply_inner(Action::SaveAs(path))?;
                }
            }
            Action::FirstSave(path) => {
                self.message = copy_text(&self.owner.first_save(&path, StorageLimits::default())?);
            }
            Action::SaveAs(path) => {
                self.owner.check_destination_change()?;
                if self
                    .owner
                    .association()
                    .is_some_and(|a| self.known_agent_effects.contains(a.path()))
                {
                    self.message = "A contains the agent command's effect as of its proven save; your current edits are unchanged. Save As first saves this current edit at A and omits that effect. Confirm this separate successor save.".into();
                    self.choice = Some(Choice::SuccessorSave(Some(path)));
                } else {
                    self.message = copy_text(&self.owner.save_as(&path, StorageLimits::default())?);
                }
            }
            Action::PreviewRecovery(target) => {
                self.owner.prepare_recovery(target)?;
                self.save_disclosure = self.owner.recovery_save_disclosure()?;
                self.message = format!(
                    "Editing is read-only while your current work is saved, then the selected rebound recovery point is opened. Your prior edit remains an ordinary working branch. {} {}",
                    self.save_disclosure,
                    self.owner.selection_availability()?
                );
                self.choice = Some(Choice::Recovery);
            }
            Action::OpenRecovery => {
                self.choice = None;
                if self.owner.dirty()? && !self.owner.has_unresolved_publication() {
                    self.save_disclosure = self.owner.recovery_save_disclosure()?;
                }
                let mut view = None;
                let result = self.owner.select_local_with_activation(|core| {
                    view = Some(PreparedView::prepare(core)?);
                    Ok(())
                });
                self.message = match &result {
                    ProjectSelectionResult::Activated(report) => {
                        self.view = view;
                        format!(
                            "Opened rebound recovery point in {}. Your prior work remains saved in its working branch.",
                            report.path.display()
                        )
                    }
                    ProjectSelectionResult::Unknown => self.unknown_text(),
                    ProjectSelectionResult::CommittedWithError(error) => format!(
                        "The selection committed; editing remains read-only while attachment is reconciled: {error}"
                    ),
                    ProjectSelectionResult::Refused(error) => {
                        self.message = if self.owner.dirty()? {
                            "Your current edit is unchanged. The save did not complete, so the recovery point was not opened. ".into()
                        } else {
                            "Your current work was saved in its working branch. The recovery point was not opened. Editing continues there. ".into()
                        };
                        let prefix = self.message.clone();
                        self.message =
                            format!("{prefix}{error}. {}", self.owner.selection_availability()?);
                        if matches!(error, BundleError::Capacity(_)) {
                            self.message.push_str(" There is not enough room to reopen the proposed project. Remove an eligible working branch, then retry this same selected point.");
                        }
                        self.message.clone()
                    }
                };
                self.message.push(' ');
                self.message.push_str(&self.save_disclosure);
                #[cfg(test)]
                {
                    self.last_selection = Some(result);
                }
            }
            Action::Retry => {
                let destination = self.owner.association().map(|a| a.path().to_path_buf());
                let local_media = self.owner.pending_local_media_edit();
                let pending_agent = !local_media && self.owner.pending_agent_command();
                let reconciliation = if self.owner.has_prepared_selection() {
                    self.apply_inner(Action::OpenRecovery)?;
                    Ok(())
                } else {
                    let result = self.owner.reconcile_active().map(|_| ());
                    self.message = "A's destination was checked; current edits and their Saved baseline are unchanged.".into();
                    result
                };
                // A failed ordinary/first-save Retry must still reach the phase-aware probe.
                self.offer = self.owner.probe_active()?;
                if local_media
                    && self.offer.is_none()
                    && !self.owner.has_unresolved_publication()
                    && self.owner.active_publication_state()? == PublicationState::Committed
                    && !self.owner.dirty()?
                    && let Some(path) = destination
                {
                    self.view = Some(PreparedView::prepare(self.owner.core())?);
                    self.message = format!("Saved {}.", path.display());
                    return Ok(());
                }
                if pending_agent && !self.owner.has_unresolved_publication() {
                    if self.owner.active_publication_state()? == PublicationState::Committed {
                        self.message.push_str(" A contains the agent command's effect as of its proven save; your current edits are unchanged. A later Save is a separate successor and will disclose that omission.");
                        if let Some(path) = destination {
                            self.known_agent_effects.insert(path);
                        }
                    } else {
                        self.message.push_str(" A shows the older or absent root; the pending command was not proved committed. Your current edits are unchanged.");
                    }
                }
                if self
                    .offer
                    .as_ref()
                    .is_some_and(|p| p.eligibility == RescueEligibility::Eligible)
                {
                    self.message.push_str(" A's save outcome is unknown. Your edits are still in this session. Save rescue copy is available.");
                }
                reconciliation?;
            }
            Action::Abandon => {
                self.message = self.owner.abandon_recovery()?;
                self.message
                    .push_str(" Selection explicitly abandoned. You may now change destination.");
                self.choice = None;
            }
            Action::PreviewRescue => {
                self.offer = self.owner.probe_active()?;
                let offer = self.offer.as_ref().ok_or(BundleError::HistoryChanged)?;
                let capture = self
                    .owner
                    .prepare_rescue(offer)?
                    .ok_or(BundleError::HistoryChanged)?;
                let selection = self
                    .owner
                    .preview_rescue(capture, self.owner.store()?.limits().clone())?;
                let consent = selection.consent();
                self.message = rescue_preview(&selection);
                self.message
                    .push_str(&self.owner.rescue_handoff_disclosure(&selection)?);
                self.choice = Some(Choice::Rescue {
                    selection: Box::new(selection),
                    consent,

                    omission: false,
                });
            }

            Action::ConsentOmission => {
                let Some(Choice::Rescue {
                    selection,
                    consent,
                    omission,
                    ..
                }) = &mut self.choice
                else {
                    return Err(BundleError::HistoryChanged);
                };
                selection.consent_omission(consent)?;
                *omission = true;
            }
            Action::RescueTo(path) => {
                let inspection = self.owner.inspect_rescue_destination(&path)?;
                self.rescue_with_inspection(&inspection)?;
                self.owner.set_path_spelling(&path);
            }
            Action::Cancel => {
                if let Some(Choice::Rescue { selection, .. }) = self.choice.take() {
                    self.owner.cancel_rescue_selection(*selection)?;
                }
                self.message = if self.owner.has_unresolved_publication() {
                    "Rescue copy was not saved. Editing remains read-only while A's save or selection is unresolved.".into()
                } else if self.owner.has_prepared_selection() {
                    "Cancelled. Your current edit is unchanged; the selected point remains prepared for retry or explicit abandonment.".into()
                } else {
                    "Cancelled. Your current edit is unchanged.".into()
                };
                self.choice = None;
            }
            Action::PreviewRetirement(branch) => {
                self.message = self.owner.retirement_disclosure(&branch)?;
                self.choice = Some(Choice::Remove {
                    branch,
                    root: self.owner.root_sha256()?,
                });
            }
            Action::RemoveBranch => {
                let Some(Choice::Remove { branch, root }) = self.choice.take() else {
                    return Err(BundleError::HistoryChanged);
                };
                let report = self.owner.retire_working_branch(&branch, &root, true)?;
                #[cfg(test)]
                {
                    self.last_retirement = Some(report);
                }
                #[cfg(not(test))]
                {
                    let _ = report;
                }
                self.message = "Working branch removed. Independent recovery, evidence, readers and source holds may retain its bytes. Retry uses the same selected point.".into();
            }
            Action::PreviewForget => {
                let point = self
                    .owner
                    .acknowledged_recovery_point()?
                    .ok_or(BundleError::HistoryChanged)?;
                self.message = format!(
                    "Forget the older recovery point from A: {}. Its history will no longer be offered by this rescue record. Independent evidence, readers and recovery roots can still retain these bytes. This does not settle A.",
                    point.sha256
                );
                self.choice = Some(Choice::Forget {
                    point,
                    root: self.owner.root_sha256()?,
                });
            }
            Action::Forget => {
                let Some(Choice::Forget { point, root }) = self.choice.take() else {
                    return Err(BundleError::HistoryChanged);
                };
                let report = self
                    .owner
                    .retire_rescue_recovery_point(&point, &root, true)?;
                #[cfg(test)]
                {
                    self.last_retirement = Some(report);
                }
                #[cfg(not(test))]
                {
                    let _ = report;
                }
                self.message = "The older recovery point from A was explicitly forgotten. Independent references remain.".into();
            }
            Action::Reconcile(path) => {
                let pending = self.owner.pending_agent_command_at(&path);
                let state = self.owner.reconcile_retained_destination(&path)?;
                self.message = format!(
                    "{}: {state:?}. Current edits and their Saved baseline are unchanged.",
                    path.display()
                );
                if pending && state == PublicationState::Committed {
                    self.message.push_str(" A contains the agent command's effect as of its proven save; your current edits are unchanged.");
                    self.known_agent_effects.insert(path.clone());
                }
                if state == PublicationState::Committed && self.owner.is_capture_destination(&path)
                {
                    self.message.push_str(" This destination holds a copy as of capture. Editing continues in the current session; you can open it separately read-only.");
                    if self.owner.completed_capture_backs_recovery(&path)? {
                        self.message.push_str(" It retains archived recovery states; close this editing context before opening the copy for editing.");
                    } else {
                        self.message.push_str(" A separate editable open requires explicit release of its completed destination owner.");
                    }
                }
            }
            Action::PreviewRelease(path) => {
                if self.owner.completed_capture_backs_recovery(&path)? {
                    self.message = "This copy retains archived recovery states. Keep it while this editing context is open. You can open it separately read-only; close this context before opening the copy for editing.".into();
                    self.choice = None;
                    return Ok(());
                }
                self.message = format!(
                    "Release {} for a separate editable open, only after verified commit. This will not switch editing, release A's source data or refund rescue slots.",
                    path.display()
                );
                self.choice = Some(Choice::Release(path));
            }
            Action::Release => {
                let Some(Choice::Release(path)) = self.choice.take() else {
                    return Err(BundleError::HistoryChanged);
                };
                self.owner.release_completed_capture(&path)?;
                self.message = "Completed capture owner explicitly released for a separate editable open. Current editing and original source retention are unchanged.".into();
            }
            Action::SaveSession(ref branch) | Action::CloseSession(ref branch) => {
                let close = matches!(&action, Action::CloseSession(_));
                let (_, mut guard) = self
                    .owner
                    .durable_sessions()
                    .into_iter()
                    .find(|(_, guard)| guard.branch_id() == branch)
                    .ok_or(BundleError::HistoryChanged)?;
                self.owner.persist_durable_branch(&mut guard)?;
                if close {
                    self.owner.close_durable_branch(&guard)?;
                }
                self.message = "Session saved. Retirement eligibility has been rechecked; a live session or required base remains protected.".into();
            }
            Action::OpenCapture(_) => {
                return Err(BundleError::Identity(
                    "Open B is handled by the project window".into(),
                ));
            }
        }
        Ok(())
    }
    fn rescue_with_inspection(
        &mut self,
        inspection: &kinewright_project::namespace::DestinationInspection,
    ) -> Result<(), BundleError> {
        let path = inspection.path();
        let Some(Choice::Rescue {
            selection, consent, ..
        }) = self.choice.take()
        else {
            return Err(BundleError::HistoryChanged);
        };
        let loss = rescue_preview(&selection);
        let mut view = None;
        let outcome =
            self.owner
                .rescue_with_activation(*selection, &consent, inspection, |core| {
                    view = Some(PreparedView::prepare(core)?);
                    Ok(())
                })?;
        self.finish_rescue(&outcome, view, path, &loss);
        Ok(())
    }
    fn finish_rescue(
        &mut self,
        outcome: &kinewright_project::bundle_rescue::RescueOutcome,
        view: Option<PreparedView>,
        path: &Path,
        loss: &str,
    ) {
        self.message = if outcome.activated {
            self.view = view;
            format!(
                "Rescue copy saved to {}. Editing continues in B. A may also contain a copy from this session; its save outcome is unknown. {} {loss}",
                path.display(),
                outcome.disclosure
            )
        } else if matches!(outcome.status, CopyStatus::Committed(_)) {
            outcome.disclosure.clone()
        } else if self.owner.has_prepared_selection() {
            "B's save outcome is unknown. Editing remains read-only while A's save or selection is unresolved.".into()
        } else {
            "B's save outcome is unknown. Editing continues in the original session.".into()
        };
        #[cfg(test)]
        {
            self.last_rescue = Some(outcome.clone());
        }
    }
    fn unknown_text(&self) -> String {
        if self.owner.preliminary_save_pending() {
            "Your current save outcome is unknown. Editing is read-only while it is checked; the recovery point has not been opened.".into()
        } else {
            "Your current work is durable in the project at its current location. Editing is read-only while the recovery selection is checked. If this storage never comes back, Save rescue copy is the way to keep your work. Closing can discard the only accessible copy in this session.".into()
        }
    }
    #[allow(clippy::too_many_lines)]
    pub fn show(&self, ui: &mut egui::Ui) -> Option<Action> {
        let mut action = None;
        ui.label(&self.message);
        if let Some(message) = self.host.as_ref().and_then(|host| host.edits.notice()) {
            ui.label(message);
            if ui.button("Dismiss edit notice").clicked() {
                return Some(Action::DismissManualNotice);
            }
        }
        if self.retention_lost {
            ui.label("Queries and history export remain available. Close this editing context explicitly to end retention.");
            return None;
        }
        if let Some(host) = &self.host {
            return host.show(ui);
        }
        if self.owner.has_prepared_selection() {
            ui.label(self.owner.selection_availability().unwrap_or_default());
        }
        match &self.choice {
            Some(Choice::SuccessorSave(_)) => {
                if ui
                    .button("Save this current edit without that agent effect")
                    .clicked()
                {
                    action = Some(Action::ConfirmSuccessorSave);
                }
            }
            Some(Choice::Recovery) => {
                if ui
                    .button("Save current work, then open recovery point")
                    .clicked()
                {
                    action = Some(Action::OpenRecovery);
                }
            }
            Some(Choice::Rescue {
                selection,
                omission,
                ..
            }) => {
                if !selection.omissions().is_empty()
                    && !omission
                    && ui
                        .button("Omit these unavailable recovery points")
                        .clicked()
                {
                    action = Some(Action::ConsentOmission);
                }
                if (selection.omissions().is_empty() || *omission)
                    && ui.button("Save rescue copy to…").clicked()
                    && let Some(path) = rfd::FileDialog::new()
                        .add_filter("Kinewright project", &["kinewright"])
                        .save_file()
                {
                    action = Some(Action::RescueTo(path));
                }
            }
            Some(Choice::Remove { .. }) => {
                if ui.button("Confirm working branch loss").clicked() {
                    action = Some(Action::RemoveBranch);
                }
            }
            Some(Choice::Forget { .. }) => {
                if ui
                    .button("Forget the older recovery point from A")
                    .clicked()
                {
                    action = Some(Action::Forget);
                }
            }
            Some(Choice::Release(_)) => {
                if ui.button("Release completed destination owner").clicked() {
                    action = Some(Action::Release);
                }
            }
            None => {
                if ui.button("Retry A / selection").clicked() {
                    action = Some(Action::Retry);
                }
                if self
                    .offer
                    .as_ref()
                    .is_some_and(|p| p.eligibility == RescueEligibility::Eligible)
                    && ui.button("Save rescue copy").clicked()
                {
                    action = Some(Action::PreviewRescue);
                }
                for failure in &self.retained_task_failures {
                    ui.label(&failure.disclosure);
                }
                if !self.frozen {
                    for (index, point) in self.points.iter().enumerate() {
                        if ui
                            .button(format!("Open rebound recovery point {}", index + 1))
                            .clicked()
                        {
                            action = Some(Action::PreviewRecovery(point.clone()));
                        }
                    }
                    for work in &self.retained_task_work {
                        ui.label(&work.disclosure);
                        if work.stopped
                            && work.cleanup_settled
                            && work.available
                            && !work.open_on_timeline
                            && work.reviewed_on.is_none()
                            && !self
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
                            action = Some(Action::PreviewRecovery(
                                RecoverySelection::WorkingBranch(work.source.branch.clone()),
                            ));
                        }
                    }
                    for (branch, blockers) in &self.branches {
                        ui.label(format!(
                            "Working branch {}: {}",
                            branch.as_str(),
                            blockers.join(" ")
                        ));
                        if blockers.is_empty()
                            && !self.retained_task_branches.contains(branch)
                            && !self
                                .retained_task_failures
                                .iter()
                                .any(|failure| failure.branch.is_none())
                            && ui
                                .button(format!("Save current edit, then open {}", branch.as_str()))
                                .clicked()
                        {
                            action = Some(Action::PreviewRecovery(
                                RecoverySelection::WorkingBranch(branch.clone()),
                            ));
                        }
                        if self.candidates.contains(branch)
                            && ui
                                .button(format!("Remove this working branch {}", branch.as_str()))
                                .clicked()
                        {
                            action = Some(Action::PreviewRetirement(branch.clone()));
                        }
                        for (name, guard) in self.owner.durable_sessions() {
                            if guard.branch_id() == branch || &guard.base().target_branch == branch
                            {
                                ui.label(format!("This branch is in use by {name} / specialist base. Save or close that session first."));
                                if ui.button(format!("Save this session: {name}")).clicked() {
                                    action = Some(Action::SaveSession(guard.branch_id().clone()));
                                }
                                if ui.button(format!("Close this session: {name}")).clicked() {
                                    action = Some(Action::CloseSession(guard.branch_id().clone()));
                                }
                            }
                        }
                    }
                    if self
                        .owner
                        .acknowledged_recovery_point()
                        .ok()
                        .flatten()
                        .is_some()
                        && ui
                            .button("Forget the older recovery point from A…")
                            .clicked()
                    {
                        action = Some(Action::PreviewForget);
                    }
                }
                for (path, state) in &self.destinations {
                    if *state == PublicationState::Committed
                        && self.owner.is_capture_destination(path)
                        && ui
                            .button(format!("Open B read-only: {}", path.display()))
                            .clicked()
                    {
                        action = Some(Action::OpenCapture(path.clone()));
                    }
                    if ui
                        .button(format!("Check {} ({state:?})", path.display()))
                        .clicked()
                    {
                        action = Some(Action::Reconcile(path.clone()));
                    }
                    if *state == PublicationState::Committed
                        && self.owner.is_capture_destination(path)
                        && ui
                            .button(format!("Release completed copy {}…", path.display()))
                            .clicked()
                    {
                        action = Some(Action::PreviewRelease(path.clone()));
                    }
                }
            }
        }
        if self.choice.is_some() && ui.button("Cancel").clicked() {
            action = Some(Action::Cancel);
        }
        if self.owner.has_prepared_selection() && !self.owner.has_unresolved_publication() {
            ui.label("Abandoning the selection lets a session-only point go. A crash can lose it.");
            if ui.button("Abandon this selection explicitly").clicked() {
                action = Some(Action::Abandon);
            }
        }
        action
    }
}
const RETENTION_LOST_TEXT: &str = kinewright_agent::writer_host::RETENTION_LOST;
const RECOVERY_REOPEN_TEXT: &str = kinewright_agent::writer_host::RECOVERY_REOPEN;

fn copy_text(status: &CopyStatus) -> String {
    match status {
        CopyStatus::Committed(report) => format!("Saved {}.", report.path.display()),
        CopyStatus::CleanupPending { diagnostic } => format!("Save failed; cleanup pending. {diagnostic}"),
        CopyStatus::DurabilityUnknown => "This destination's save outcome is unknown. Your edits are still in this session. Retry A to check it.".into(),
        CopyStatus::DefinitelyUnpublished => "Save did not complete. Your current edit is unchanged.".into(),
        CopyStatus::CommittedWithError { diagnostic } => format!("The root was saved, but its attachment still needs reconciliation. {diagnostic}"),
    }
}
fn rescue_preview(selection: &RescueSelection) -> String {
    let mut text = String::from("Save a rescue copy with all Undo and Redo kept. ");
    if !selection.omissions().is_empty() {
        text.push_str("Older recovery points from A are not in the rescue copy. ");
        for omission in selection.omissions() {
            let _ = write!(
                text,
                "{} {}: {} ({}) ",
                omission.role, omission.root.sha256, omission.cause, omission.operation
            );
        }
        if selection
            .omissions()
            .iter()
            .any(|o| o.role == "acknowledged_root")
        {
            text.push_str(
                "The recovery point for A's last acknowledged save is not in the rescue copy. ",
            );
        }
    }
    text
}

#[cfg(test)]
#[path = "ja1_attachment_tests.rs"]
pub(crate) mod tests;

#[cfg(all(test, target_os = "linux"))]
impl Ja1Attachment {
    /// Explicit fixture port for tests that must kill and reopen a child host.
    pub(crate) fn launch_fixture_child(
        &mut self,
        root: &Path,
        project: String,
        roots: kinewright_agent::writer_host::SessionRoots,
    ) -> Result<(), BundleError> {
        use std::os::unix::fs::PermissionsExt;
        let quote = |path: &Path| format!("'{}'", path.to_string_lossy().replace('\'', "'\\''"));
        let wrapper = root.join("writer-host-fixture");
        std::fs::write(
            &wrapper,
            format!(
                "#!/bin/sh\nexport KINEWRIGHT_C4_RECOVERY_FIXTURE_ROOT={}\nexec {} \"$@\"\n",
                quote(&root.join("fixture-machine")),
                quote(&host::executable()),
            ),
        )?;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700))?;
        self.launch_host_at(&wrapper, project, roots)
    }

    pub(crate) fn launch_protocol_fixture(
        &mut self,
        roots: kinewright_agent::writer_host::SessionRoots,
        scheduler: PathBuf,
        fixture: &kinewright_agent::writer_host::ProtocolFixture,
    ) -> Result<kinewright_agent::writer_host::WriterHost, BundleError> {
        use kinewright_agent::writer_host::{
            HostConfig, HostOrigin, HostSnapshot, HostSourceBinding, SourceServer, WriterHost,
        };
        let transfer = self.owner.prepare_host_attachment()?;
        let context = Arc::downgrade(&self.originating_context);
        let retained_context = context.clone();
        let server = if let Some(reader) = transfer.source_service {
            SourceServer::start(reader)
        } else {
            SourceServer::start_context(move || {
                if context
                    .upgrade()
                    .is_some_and(|live| live.load(std::sync::atomic::Ordering::Acquire))
                {
                    Ok(())
                } else {
                    Err(BundleError::Identity("fixture GUI context closed".into()))
                }
            })
        }
        .map_err(|error| BundleError::Corrupt(error.to_string()))?;
        let (writer, issuer) = WriterHost::start_protocol_fixture_with_issuer(
            HostConfig {
                data_dir: Some(scheduler.with_extension("voice-data")),
                desktop_notifications: false,
                scheduler_settings: Some(scheduler),
                project: "c4-notes".into(),
                path: transfer.named_path,
                roots,
                origin: HostOrigin::Gui {
                    initial_snapshot: Some(
                        HostSnapshot::from_history(transfer.history)
                            .map_err(|error| BundleError::Corrupt(error.to_string()))?,
                    ),
                    retention: HostSourceBinding {
                        inputs: transfer.source.as_ref().map(|_| transfer.inputs.clone()),
                        source: transfer.source.clone(),
                        callback: server.bootstrap(),
                    },
                    expected_root_sha256: transfer.expected_root_sha256,
                    expected_project_id: transfer.project_id,
                },
            },
            fixture,
        )
        .map_err(|error| BundleError::Corrupt(error.to_string()))?;
        let cut = self.owner.freeze_host_cut()?;
        self.owner.complete_host_cut(&cut, None, None)?;
        self.host = Some(host::HostAttachment::connected(
            writer.client(),
            transfer.source,
            transfer.inputs,
            server,
            retained_context,
        )?);
        self.host
            .as_mut()
            .expect("connected fixture")
            .set_fixture_issuer(issuer);
        self.view = Some(PreparedView::prepare(self.owner.core())?);
        self.start_host_manual()?;
        Ok(writer)
    }

    pub(crate) fn replace_fixture_editor(
        &mut self,
        writer: &kinewright_agent::writer_host::WriterHost,
    ) {
        use kinewright_agent::writer_host::{AttachmentRole, HostCommand};
        let host = self.host.as_mut().unwrap();
        let reply = host.client.request(HostCommand::Detach).unwrap();
        assert!(reply.error.is_none(), "TE13_FIX5_DETACH_OLD_EDITOR");
        let roots = host.client.bootstrap().roots;
        host.client = writer
            .attach(
                "fix5-fresh-studio-editor".into(),
                AttachmentRole::Editor,
                roots,
            )
            .unwrap();
        host.manual = None;
    }
}

#[cfg(all(test, target_os = "linux"))]
#[path = "manual_value_tests.rs"]
mod manual_value_tests;

#[cfg(all(test, target_os = "linux"))]
mod voice_action_tests;
