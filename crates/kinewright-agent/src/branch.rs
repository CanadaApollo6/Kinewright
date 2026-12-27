use std::{collections::BTreeSet, sync::Arc};

use kinewright_core::{
    BatchError, Command, CoreDisconnected, Document, Event, IncidentCode, IncidentEvidence,
    IncidentObservation, IncidentSubject, OpError, Operation, Query, QueryResult,
    RejectionIncident, TimelineRevision,
};
use kinewright_project::operation_actor::Core;
use thiserror::Error;

mod model_replay;

/// An isolated edit lineage owned by one agent thread.
#[derive(Clone)]
pub struct TimelineBranch {
    name: Arc<str>,
    base_revision: TimelineRevision,
    base_document: Arc<Document>,
    core: Core,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchComparison {
    pub name: Arc<str>,
    pub base_revision: TimelineRevision,
    pub branch_revision: TimelineRevision,
    pub base_document: Arc<Document>,
    pub document: Arc<Document>,
    pub operations: Arc<kinewright_project::operation_history::OwnerOperations>,
}

impl BranchComparison {
    fn selected_indices(
        &self,
        one_based_indices: &[usize],
    ) -> Result<BTreeSet<usize>, BranchError> {
        let available = &self.operations;
        let mut unique = BTreeSet::new();
        for &index in one_based_indices {
            if index == 0 || index > available.len() {
                return Err(BranchError::InvalidOperationIndex {
                    index,
                    maximum: available.len(),
                });
            }
            if !unique.insert(index) {
                return Err(BranchError::DuplicateOperationIndex(index));
            }
        }
        Ok(unique)
    }

    #[must_use]
    pub fn requires_full_merge(&self) -> bool {
        self.base_document.motion_tracks != self.document.motion_tracks
            || self
                .operations
                .iter()
                .any(|operation| matches!(operation.edit(), Operation::SetMotionTrack { .. }))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchApplyOutcome {
    NoChanges,
    Applied {
        revision: TimelineRevision,
        document: Arc<Document>,
        operation_count: usize,
    },
    Conflict {
        expected: TimelineRevision,
        actual: TimelineRevision,
    },
    Rejected {
        operations: Vec<Operation>,
        error: BatchError,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum BranchError {
    #[error(transparent)]
    CoreDisconnected(#[from] CoreDisconnected),
    #[error(transparent)]
    InvalidBase(#[from] OpError),
    #[error("branch returned an unexpected response")]
    UnexpectedResponse,
    #[error(transparent)]
    Actor(#[from] kinewright_project::operation_actor::Error),
    #[error(transparent)]
    Refused(#[from] kinewright_project::operation_actor::Refusal),
    #[error("cherry-pick operation index {index} is outside the one-based range 1..={maximum}")]
    InvalidOperationIndex { index: usize, maximum: usize },
    #[error("cherry-pick operation index {0} occurs more than once")]
    DuplicateOperationIndex(usize),
    #[error(
        "Saved motion tracks and their keys must stay together. Merge all on the original revision or redo the edits on the latest project."
    )]
    MotionTrackRequiresMerge,
    #[error("Cannot verify the model for this edit. Recreate it on the latest project.")]
    ModelDependencyChanged,
    #[error(
        "This edit exceeds the project's history capacity. Try a smaller edit or start a new project."
    )]
    HistoryCapacity,
}

impl BranchError {
    /// The incident code this branch refusal carries (`IN1b` §6.3 rule 6).
    ///
    /// Declared in the agent crate rather than in core, because `IN1b` §2.2
    /// rule 8 keeps the four out-of-core typed enums where they are: core owns
    /// the code and the policy class, not the code's trigger.
    ///
    /// `InvalidBase(OpError)` **delegates** to [`OpError::incident_code`]: a
    /// rejected base document is a rejected operation, and telling the person
    /// *"start a new agent thread"* for a duplicate clip id would be false.
    /// The branch's own refusals take `agent_branch_rejected`.
    #[must_use]
    pub const fn incident_code(&self) -> IncidentCode {
        match self {
            Self::InvalidBase(error) => error.incident_code(),
            Self::CoreDisconnected(_)
            | Self::UnexpectedResponse
            | Self::Actor(_)
            | Self::Refused(_)
            | Self::InvalidOperationIndex { .. }
            | Self::HistoryCapacity
            | Self::MotionTrackRequiresMerge
            | Self::ModelDependencyChanged
            | Self::DuplicateOperationIndex(_) => {
                IncidentCode::Rejection(RejectionIncident::AgentBranch)
            }
        }
    }

    /// An observation from this refusal, with the caller's subject.
    ///
    /// **Evidence follows the code** (`IN1b` §3.4 rule 24): the delegating arm
    /// supplies [`IncidentEvidence::OpError`] with the inner family and
    /// **never** a `reason` string, and branch refusals supply
    /// [`IncidentEvidence::Branch`].
    ///
    /// The subject is the caller's because the error does not know it: the
    /// branch refusals are the chat panel's own, `IncidentSubject::Agent`
    /// (Appendix B rows 41 and 45), while `InvalidBase` carries the rejected
    /// operation's subject, which only the caller holding that operation can
    /// name.
    #[must_use]
    pub fn incident_observation(
        &self,
        subject: IncidentSubject,
        revision: TimelineRevision,
    ) -> IncidentObservation {
        let evidence = match self {
            Self::InvalidBase(error) => {
                return IncidentObservation::from_op_error(error, subject, revision);
            }
            Self::CoreDisconnected(_)
            | Self::UnexpectedResponse
            | Self::Actor(_)
            | Self::Refused(_)
            | Self::InvalidOperationIndex { .. }
            | Self::HistoryCapacity
            | Self::MotionTrackRequiresMerge
            | Self::ModelDependencyChanged
            | Self::DuplicateOperationIndex(_) => IncidentEvidence::Branch {
                reason: self.to_string(),
            },
        };
        IncidentObservation {
            code: self.incident_code(),
            subject,
            observed: self.to_string(),
            allowed: None,
            evidence,
            revision,
            name: None,
            transient: false,
        }
    }
}

fn fresh_origin() -> Result<kinewright_project::operation_history::CreationOrigin, BranchError> {
    Ok(kinewright_project::operation_history::CreationOrigin {
        branch: kinewright_project::bundle_records::BranchId::fresh()
            .map_err(|_| BranchError::UnexpectedResponse)?,
        batch: kinewright_project::bundle_records::BatchId::fresh()
            .map_err(|_| BranchError::UnexpectedResponse)?,
    })
}
impl TimelineBranch {
    /// Use a private actor as a comparison branch.
    ///
    /// # Errors
    /// Returns the actor refusal if its baseline cannot be read.
    pub fn from_preview(name: &str, core: Core) -> Result<Self, BranchError> {
        let document = core.baseline_document()?;
        Ok(Self {
            name: name.into(),
            base_revision: TimelineRevision::default(),
            base_document: document,
            core,
        })
    }
    /// Fork the current live document as a delta branch.
    ///
    /// # Errors
    /// Returns an actor, capacity or branch identity refusal.
    pub fn fork(
        name: impl Into<Arc<str>>,
        live: &Core,
        inherit_revision: bool,
    ) -> Result<Self, BranchError> {
        let (core, revision) = live.fork(
            kinewright_project::operation_history::Role::Task,
            fresh_origin()?,
            inherit_revision,
        )?;
        let document = core.baseline_document()?;
        Ok(Self {
            name: name.into(),
            base_revision: revision,
            base_document: document,
            core,
        })
    }
    pub(crate) fn from_registered(name: &str, base_document: Arc<Document>, core: Core) -> Self {
        Self {
            name: name.into(),
            base_revision: TimelineRevision(0),
            base_document,
            core,
        }
    }
    /// Create an empty edit lineage from one immutable live-project snapshot.
    ///
    /// # Errors
    ///
    /// Returns an error if the base document is invalid.
    pub fn new(
        pool: &kinewright_project::operation_history::HistoryPool,
        name: impl Into<Arc<str>>,
        base_revision: TimelineRevision,
        base_document: Arc<Document>,
    ) -> Result<Self, BranchError> {
        let core = Core::spawn(
            pool,
            kinewright_project::operation_history::Role::Task,
            fresh_origin()?,
            base_document,
        )?;
        let base_document = core.baseline_document()?;
        Ok(Self {
            name: name.into(),
            base_revision,
            base_document,
            core,
        })
    }

    /// The same lineage, with the branch core's revision counter **seeded at
    /// the live revision** (IN2 §3.3 rules 15–16).
    ///
    /// [`Self::new`] spawns at `TimelineRevision::default()`, so a branch's
    /// counter is independent of live's and `BranchComparison.branch_revision`
    /// counts edits rather than naming a revision. That is the right shape for
    /// the chat panel and is left exactly as it is: `new` is unchanged and no
    /// chat-panel assertion moves. An investigator session needs the other
    /// shape, because the operations it proves on the branch are proved
    /// against the document an approval will apply them to, and its proposal's
    /// `base_revision` must be a **live** revision a reader can compare with
    /// `ProjectSession.revision`.
    ///
    /// Its limit, stated: the seed is live's revision at *session start*,
    /// which equals the incident's own revision only if live has not moved
    /// since the incident opened. IN2 §4.4's single retry is what handles the
    /// case where it has.
    ///
    /// # Errors
    ///
    /// Returns an error if the base document is invalid.
    pub fn new_at(
        pool: &kinewright_project::operation_history::HistoryPool,
        name: impl Into<Arc<str>>,
        base_revision: TimelineRevision,
        base_document: Arc<Document>,
    ) -> Result<Self, BranchError> {
        let core = Core::spawn_at_revision(
            pool,
            kinewright_project::operation_history::Role::Task,
            fresh_origin()?,
            base_document,
            base_revision,
        )?;
        let base_document = core.baseline_document()?;
        Ok(Self {
            name: name.into(),
            base_revision,
            base_document,
            core,
        })
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    #[must_use]
    pub const fn base_revision(&self) -> TimelineRevision {
        self.base_revision
    }

    #[must_use]
    pub fn base_document(&self) -> Arc<Document> {
        Arc::clone(&self.base_document)
    }

    #[must_use]
    pub fn core(&self) -> Core {
        self.core.clone()
    }

    /// Return the branch head and only the edits still represented by its undo stack.
    ///
    /// # Errors
    ///
    /// Returns an error if the branch actor has stopped or returns an invalid response.
    pub fn compare(&self) -> Result<BranchComparison, BranchError> {
        let Event::QueryResult(QueryResult::Snapshot {
            revision: branch_revision,
            document,
        }) = self.core.request(Command::Query(Query::Snapshot))?
        else {
            return Err(BranchError::UnexpectedResponse);
        };
        let operations = Arc::new(self.core.operations(false)?);
        Ok(BranchComparison {
            name: Arc::clone(&self.name),
            base_revision: self.base_revision,
            branch_revision,
            base_document: Arc::clone(&self.base_document),
            document,
            operations,
        })
    }

    /// Apply every branch edit to the live project as one optimistic transaction.
    ///
    /// # Errors
    ///
    /// Returns an error if either actor has stopped or returns an invalid response.
    pub fn merge_into(&self, live: &Core) -> Result<BranchApplyOutcome, BranchError> {
        let operations = self.compare()?.operations;
        if operations.is_empty() {
            return Ok(BranchApplyOutcome::NoChanges);
        }
        apply_to_live(live, self.base_revision, operations.operations().to_owned())
    }

    /// Apply selected branch operations to the live project as one transaction.
    /// Indices are stable and one-based, matching the comparison view presented to users.
    ///
    /// # Errors
    ///
    /// Rejects invalid indices, mismatched model dependencies and partial saved track edits.
    pub fn cherry_pick_into(
        &self,
        live: &Core,
        expected_live_revision: TimelineRevision,
        one_based_indices: &[usize],
    ) -> Result<BranchApplyOutcome, BranchError> {
        let comparison = self.compare()?;
        if !one_based_indices.is_empty() && comparison.requires_full_merge() {
            return Err(BranchError::MotionTrackRequiresMerge);
        }
        let unique = comparison.selected_indices(one_based_indices)?;
        if unique.is_empty() {
            return Ok(BranchApplyOutcome::NoChanges);
        }
        let operations = unique
            .iter()
            .map(|index| comparison.operations[index - 1].clone())
            .collect();
        replay(
            live,
            expected_live_revision,
            operations,
            Replay::Selection(&comparison, &unique),
        )
    }
}

/// The model catalog state at the fork, retained without keeping the document alive.
#[derive(Clone, Copy, Debug)]
pub struct ProposalOrigin {
    revision: TimelineRevision,
    model_free: bool,
}

impl TimelineBranch {
    #[must_use]
    pub fn proposal_origin(&self) -> ProposalOrigin {
        ProposalOrigin {
            revision: self.base_revision,
            model_free: self.base_document.model_assets.is_empty(),
        }
    }
}

impl ProposalOrigin {
    /// Replay an investigator proposal on a later revision.
    ///
    /// # Errors
    /// Refuses unverifiable references and changes to saved tracks.
    pub fn rebase(
        self,
        live: &Core,
        expected: TimelineRevision,
        base: TimelineRevision,
        operations: Vec<Operation>,
    ) -> Result<BranchApplyOutcome, BranchError> {
        replay(
            live,
            expected,
            operations,
            Replay::Proposal {
                model_free_base: self.model_free && self.revision == base,
            },
        )
    }
}

#[derive(Clone, Copy)]
enum Replay<'a> {
    Selection(&'a BranchComparison, &'a BTreeSet<usize>),
    Proposal { model_free_base: bool },
}

/// Replay a stale proposal without an original branch snapshot.
/// Use [`ProposalOrigin::rebase`] when the branch origin is available.
///
/// # Errors
///
/// Refuses unprovable model bindings or saved track changes and propagates live actor errors.
pub fn apply_rebased_to_live(
    live: &Core,
    expected: TimelineRevision,
    operations: Vec<Operation>,
) -> Result<BranchApplyOutcome, BranchError> {
    replay(
        live,
        expected,
        operations,
        Replay::Proposal {
            model_free_base: false,
        },
    )
}

fn replay(
    live: &Core,
    expected: TimelineRevision,
    operations: Vec<Operation>,
    selection: Replay<'_>,
) -> Result<BranchApplyOutcome, BranchError> {
    if operations
        .iter()
        .any(|op| matches!(op.edit(), Operation::SetMotionTrack { .. }))
    {
        return Err(BranchError::MotionTrackRequiresMerge);
    }
    let Event::QueryResult(QueryResult::Snapshot { revision, document }) =
        live.request(Command::Query(Query::Snapshot))?
    else {
        return Err(BranchError::UnexpectedResponse);
    };
    if expected != revision {
        return Ok(BranchApplyOutcome::Conflict {
            expected,
            actual: revision,
        });
    }
    let proposal = match selection {
        Replay::Selection(branch, indices) => {
            branch.check_models(&document, indices)?;
            None
        }
        Replay::Proposal { model_free_base } => Some(model_free_base),
    };
    let tracks = !document.motion_tracks.is_empty();
    let mut candidate = (tracks || (proposal.is_some() && !document.model_assets.is_empty()))
        .then(|| (*document).clone());
    for operation in &operations {
        // A later edit can use a clip created by an earlier one. Inspect the
        // same intermediate timeline Core will see at that step.
        if let Some(model_free) = proposal
            && model_replay::unverified(
                candidate.as_ref().unwrap_or(&document),
                operation,
                model_free,
            )
        {
            return Err(BranchError::ModelDependencyChanged);
        }
        if let Some(next) = candidate.as_mut() {
            if proposal.is_some() {
                let Some(relinked) = model_replay::advance(next, operation) else {
                    return apply_to_live(live, expected, operations);
                };
                if !relinked.is_empty() {
                    return Err(BranchError::ModelDependencyChanged);
                }
            } else if operation.apply_to_unpublished(next).is_err() {
                return apply_to_live(live, expected, operations);
            }
            if next.motion_tracks != document.motion_tracks {
                return Err(BranchError::MotionTrackRequiresMerge);
            }
        }
    }
    if tracks
        && let Some(next) = &candidate
        && crate::tracked_graphics::shared::linked_keys_changed(&document, next)
    {
        return Err(BranchError::MotionTrackRequiresMerge);
    }
    apply_to_live(live, expected, operations)
}

/// Apply `operations` to `live` as one optimistic, revision-gated transaction.
///
/// Public since IN2 §4.4 rule 16: it is already the single application path
/// for both merge and cherry-pick, and the application's approve-a-proposal
/// path is the third caller of exactly the same transaction. It stays
/// **synchronous**, so the caller that holds the `IncidentId` holds the
/// answer, and it returns a `Result` rather than an outcome by value because
/// `live.request` can fail and `BranchError::{CoreDisconnected,
/// UnexpectedResponse}` is a real arm an approval path must handle.
///
/// The whole batch becomes **one** core history entry, which is the undo entry
/// a person gets for pressing Approve once.
///
/// # Errors
///
/// Returns an error if the live actor has stopped or answers something this
/// transaction cannot be.
pub fn apply_to_live(
    live: &Core,
    expected: TimelineRevision,
    operations: Vec<Operation>,
) -> Result<BranchApplyOutcome, BranchError> {
    let operation_count = operations.len();
    let outcome = match live
        .request(Command::DoBatchIfRevision {
            expected,
            operations,
        })
        .map_err(|refusal| {
            if refusal.error.is_capacity() {
                BranchError::HistoryCapacity
            } else {
                BranchError::Refused(refusal)
            }
        })? {
        Event::DocumentChanged { doc, revision, .. } => BranchApplyOutcome::Applied {
            revision,
            document: doc,
            operation_count,
        },
        Event::RevisionConflict {
            expected, actual, ..
        } => BranchApplyOutcome::Conflict { expected, actual },
        Event::BatchRejected { operations, error } => {
            BranchApplyOutcome::Rejected { operations, error }
        }
        _ => return Err(BranchError::UnexpectedResponse),
    };
    Ok(outcome)
}

#[cfg(test)]
mod tests {
    use kinewright_core::{AssetId, MediaAsset, MediaKind, Rational, TimeCode};

    use super::*;

    #[test]
    fn history_capacity_legacy_merge_and_cherry_pick_refuse_before_live_mutation() {
        let core = Core::for_test(Document {
            tracks: vec![kinewright_core::Track {
                name: None,
                id: kinewright_core::TrackId(1),
                kind: kinewright_core::TrackKind::Video,
                sync_lock: true,
                clips: vec![],
            }],
            ..Document::default()
        })
        .unwrap();
        for index in 0_usize..4000 {
            assert!(matches!(
                core.request(Command::Do(Operation::SetTrackSyncLock {
                    track: kinewright_core::TrackId(1),
                    locked: index.is_multiple_of(2)
                }))
                .unwrap(),
                Event::DocumentChanged { .. }
            ));
        }
        let before = core.export_history().unwrap();
        let revision = TimelineRevision(4000);
        assert!(matches!(
            apply_to_live(
                &core,
                revision,
                vec![
                    Operation::SetTrackSyncLock {
                        track: kinewright_core::TrackId(1),
                        locked: true
                    };
                    65_536
                ]
            ),
            Err(BranchError::HistoryCapacity)
        ));
        assert_eq!(
            core.export_history().unwrap(),
            before,
            "OVERSIZED_MERGE_AND_CHERRY_PICK_PRESERVE_LIVE_HISTORY"
        );
    }

    /// `IN1b` §6.3 rule 6, §3.4 rule 24 and §7 item 10's agent half: every
    /// `BranchError` names a code, and `InvalidBase` **delegates** rather than
    /// falling back to a `reason` string.
    ///
    /// Core's `in1b_evidence_follows_the_code_for_every_delegating_producer`
    /// covers `BatchError`'s two delegating arms; the `BranchError` half lives
    /// here, because the enum lives in this crate (§2.2 rule 8).
    #[test]
    fn in1b_branch_error_names_a_code_and_the_base_rejection_delegates() {
        use kinewright_core::{ClipId, IncidentFamily};

        let agent_branch = IncidentCode::Rejection(RejectionIncident::AgentBranch);
        for error in [
            BranchError::CoreDisconnected(CoreDisconnected),
            BranchError::UnexpectedResponse,
            BranchError::InvalidOperationIndex {
                index: 4,
                maximum: 2,
            },
            BranchError::DuplicateOperationIndex(2),
            BranchError::ModelDependencyChanged,
        ] {
            assert_eq!(error.incident_code(), agent_branch, "{error}");
            assert_eq!(error.incident_code().code(), "agent_branch_rejected");
            let observation =
                error.incident_observation(IncidentSubject::Agent, TimelineRevision(3));
            assert_eq!(observation.subject, IncidentSubject::Agent);
            assert_eq!(observation.observed, error.to_string());
            assert_eq!(
                observation.evidence,
                IncidentEvidence::Branch {
                    reason: error.to_string()
                },
                "the branch's own refusals carry Branch evidence"
            );
        }

        // The delegating arm: the code, the family and the evidence are the
        // inner rejection's, and a `Branch { reason }` never appears.
        let inner = OpError::MissingClip(ClipId(9));
        let invalid = BranchError::InvalidBase(inner.clone());
        assert_eq!(invalid.incident_code(), inner.incident_code());
        assert_ne!(invalid.incident_code(), agent_branch);
        let observation =
            invalid.incident_observation(IncidentSubject::Clip(ClipId(9)), TimelineRevision(3));
        assert_eq!(observation.code, inner.incident_code());
        assert_eq!(
            observation.evidence,
            IncidentEvidence::OpError {
                family: inner.incident_family(),
                op_number: None,
                message: inner.to_string(),
            }
        );
        assert_ne!(inner.incident_family(), IncidentFamily::Internal);
        assert!(
            !matches!(observation.evidence, IncidentEvidence::Branch { .. }),
            "a delegating variant never falls back to a reason string"
        );
    }

    #[test]
    fn comparison_views_share_the_actors_accounted_baseline() {
        let pool = kinewright_project::operation_history::HistoryPool::new(
            kinewright_project::operation_history::PoolLimits::default(),
        );
        let branch = TimelineBranch::new(
            &pool,
            "comparison",
            TimelineRevision(0),
            Arc::new(Document::default()),
        )
        .unwrap();
        assert!(
            Arc::ptr_eq(
                &branch.base_document,
                &branch.core.baseline_document().unwrap()
            ),
            "COMPARISON_VIEW_SHARES_THE_ACTORS_ACCOUNTED_BASELINE"
        );
        let fork = TimelineBranch::fork("fork", &branch.core, false).unwrap();
        assert!(
            Arc::ptr_eq(&fork.base_document, &fork.core.baseline_document().unwrap()),
            "FORK_COMPARISON_HAS_NO_SECOND_BASELINE_ALLOCATION"
        );
        let preview = TimelineBranch::from_preview("preview", fork.core).unwrap();
        assert!(
            Arc::ptr_eq(
                &preview.base_document,
                &preview.core.baseline_document().unwrap()
            ),
            "PREVIEW_COMPARISON_HAS_NO_BOUNDARY_COPY"
        );
    }

    #[test]
    fn comparison_reads_empty_and_applied_delta_while_manual_workspace_is_held() {
        use kinewright_project::operation_history::{HistoryPool, PoolLimits, Role};

        let pool = HistoryPool::new(PoolLimits::default());
        let branch = TimelineBranch::new(
            &pool,
            "comparison",
            TimelineRevision(0),
            Arc::new(Document::default()),
        )
        .unwrap();
        let (lease, _) = pool.usage(Role::Task).unwrap();
        {
            let _workspace = pool.workspace(Role::Ordinary).unwrap();
            let comparison = branch.compare().unwrap();
            assert!(comparison.operations.is_empty());
            assert!(comparison.document.media_pool.is_empty());
            assert_eq!(comparison.branch_revision, TimelineRevision(0));
            assert_eq!(pool.usage(Role::Task).unwrap(), (2 * lease, 0));
        }
        assert_eq!(pool.usage(Role::Task).unwrap(), (lease, 0));

        let operations = [
            Operation::AddAsset { asset: asset(1) },
            Operation::AddAsset { asset: asset(2) },
            Operation::AddAsset { asset: asset(3) },
            Operation::AddAsset { asset: asset(4) },
        ];
        for command in [
            Command::DoBatch(operations[..2].to_vec()),
            Command::Do(operations[2].clone()),
            Command::Do(operations[3].clone()),
            Command::Undo,
        ] {
            assert!(matches!(
                branch.core().request(command).unwrap(),
                Event::DocumentChanged { .. }
            ));
        }

        let _workspace = pool.workspace(Role::Ordinary).unwrap();
        let comparison = branch.compare().unwrap();
        assert_eq!(comparison.operations.operations(), &operations[..3]);
        assert_eq!(
            comparison.document.media_pool,
            vec![asset(1), asset(2), asset(3)]
        );
        assert_eq!(comparison.branch_revision, TimelineRevision(4));
    }

    #[test]
    fn comparison_refuses_retained_capacity_and_recovers_when_a_reader_drops() {
        use kinewright_project::operation_history::{
            Error as HistoryError, HistoryPool, PoolLimits, Role,
        };

        let limits = PoolLimits::default();
        let pool = HistoryPool::new(limits);
        let branch = TimelineBranch::new(
            &pool,
            "comparison",
            TimelineRevision(0),
            Arc::new(Document::default()),
        )
        .unwrap();
        let operation = Operation::AddAsset { asset: asset(1) };
        assert!(matches!(
            branch
                .core()
                .request(Command::Do(operation.clone()))
                .unwrap(),
            Event::DocumentChanged { .. }
        ));

        let (lease, _) = pool.usage(Role::Task).unwrap();
        let capacity = limits.retained[Role::Task as usize] / lease;
        let mut readers: Vec<_> = (1..capacity).map(|_| branch.compare().unwrap()).collect();
        assert_eq!(
            branch.compare().unwrap_err(),
            BranchError::Actor(kinewright_project::operation_actor::Error::History(
                HistoryError::PoolFull(Role::Task)
            ))
        );

        drop(readers.pop().expect("at least one reader must fit"));
        let recovered = branch.compare().unwrap();
        assert_eq!(recovered.operations.operations(), &[operation]);
        assert_eq!(recovered.document.media_pool, vec![asset(1)]);
        assert_eq!(recovered.branch_revision, TimelineRevision(1));
    }

    pub(super) fn asset(id: u64) -> MediaAsset {
        MediaAsset {
            remote_locator: None,
            id: AssetId(id),
            path: format!("asset-{id}.mp4").into(),
            name: format!("asset {id}"),
            duration: TimeCode(120),
            fps: Rational::new(30, 1).unwrap(),
            kind: MediaKind::AudioVideo,
            resolution: Some((1920, 1080)),
            source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
            color_description: kinewright_core::ColorDescription::default(),
            hdr_source_metadata: Vec::new(),
            assumed_from: None,
        }
    }

    pub(super) fn live_snapshot(core: &Core) -> (TimelineRevision, Arc<Document>) {
        let Event::QueryResult(QueryResult::Snapshot { revision, document }) =
            core.request(Command::Query(Query::Snapshot)).unwrap()
        else {
            panic!("expected snapshot");
        };
        (revision, document)
    }

    #[test]
    fn merge_is_atomic_and_rejects_a_stale_base() {
        let live = Core::for_test(Document::default()).unwrap();
        let (revision, document) = live_snapshot(&live);
        let branch = TimelineBranch::new(
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
            "Agent 1",
            revision,
            document,
        )
        .unwrap();
        branch
            .core()
            .request(Command::Do(Operation::AddAsset { asset: asset(1) }))
            .unwrap();

        let merged = branch.merge_into(&live).unwrap();
        assert!(matches!(
            merged,
            BranchApplyOutcome::Applied {
                revision: TimelineRevision(1),
                operation_count: 1,
                ..
            }
        ));
        let conflict = branch.merge_into(&live).unwrap();
        assert_eq!(
            conflict,
            BranchApplyOutcome::Conflict {
                expected: TimelineRevision(0),
                actual: TimelineRevision(1),
            }
        );
        assert_eq!(live_snapshot(&live).1.media_pool.len(), 1);
        live.request(Command::Undo).unwrap();
        assert!(live_snapshot(&live).1.media_pool.is_empty());
    }

    #[test]
    fn sibling_branches_diverge_without_touching_live_state() {
        let live = Core::for_test(Document::default()).unwrap();
        let (revision, document) = live_snapshot(&live);
        let first = TimelineBranch::new(
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
            "First",
            revision,
            Arc::clone(&document),
        )
        .unwrap();
        let second = TimelineBranch::new(
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
            "Second",
            revision,
            document,
        )
        .unwrap();
        first
            .core()
            .request(Command::Do(Operation::AddAsset { asset: asset(1) }))
            .unwrap();
        second
            .core()
            .request(Command::Do(Operation::AddAsset { asset: asset(2) }))
            .unwrap();

        assert!(live_snapshot(&live).1.media_pool.is_empty());
        assert_eq!(
            first.compare().unwrap().document.media_pool[0].id,
            AssetId(1)
        );
        assert_eq!(
            second.compare().unwrap().document.media_pool[0].id,
            AssetId(2)
        );
    }

    #[test]
    fn cherry_pick_preserves_branch_order_and_validates_indices_first() {
        let live = Core::for_test(Document::default()).unwrap();
        let (revision, document) = live_snapshot(&live);
        let branch = TimelineBranch::new(
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
            "Agent 1",
            revision,
            document,
        )
        .unwrap();
        branch
            .core()
            .request(Command::DoBatch(vec![
                Operation::AddAsset { asset: asset(1) },
                Operation::AddAsset { asset: asset(2) },
            ]))
            .unwrap();

        let error = branch
            .cherry_pick_into(&live, revision, &[2, 2])
            .unwrap_err();
        assert_eq!(error, BranchError::DuplicateOperationIndex(2));
        assert!(live_snapshot(&live).1.media_pool.is_empty());

        let outcome = branch.cherry_pick_into(&live, revision, &[2]).unwrap();
        assert!(matches!(
            outcome,
            BranchApplyOutcome::Applied {
                operation_count: 1,
                ..
            }
        ));
        let (_, document) = live_snapshot(&live);
        assert_eq!(document.media_pool.len(), 1);
        assert_eq!(document.media_pool[0].id, AssetId(2));
    }

    /// IN2 §3.3 rule 16 and reviewers' S5: `new_at` seeds the branch core at
    /// the **live** revision, and `new` is unchanged.
    ///
    /// The branch-side twin of core's `in2_a_core_spawned_at_a_revision_reports_that_revision`.
    /// What it adds over core's is the wrapper's two consequences: the struct
    /// records `base_revision`, and `compare()`'s `branch_revision` reads the
    /// **seeded** counter rather than a private one starting at zero — which is
    /// exactly the difference the chat panel must not see and the investigator
    /// must.
    #[test]
    fn in2_a_branch_spawned_at_a_revision_reports_the_seed_and_leaves_new_alone() {
        const SEED: TimelineRevision = TimelineRevision(41);
        let live = Core::for_test(Document::default()).unwrap();
        let (_, document) = live_snapshot(&live);

        let seeded = TimelineBranch::new_at(
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
            "investigator",
            SEED,
            Arc::clone(&document),
        )
        .unwrap();
        assert_eq!(seeded.base_revision(), SEED);
        let before = seeded.compare().unwrap();
        assert_eq!(before.base_revision, SEED);
        assert_eq!(
            before.branch_revision, SEED,
            "the branch counter starts at live's, not at zero"
        );
        assert!(
            before.operations.is_empty(),
            "spawn_at starts with an empty op_log, so 'since spawn_at' is the whole list"
        );

        seeded
            .core()
            .request(Command::Do(Operation::AddAsset { asset: asset(7) }))
            .unwrap();
        let after = seeded.compare().unwrap();
        assert_eq!(after.branch_revision, TimelineRevision(42));
        assert_eq!(
            after.base_revision, SEED,
            "the seed does not move with an edit"
        );
        assert_eq!(after.operations.len(), 1);

        // `TimelineBranch::new` is untouched, so no chat-panel assertion moves.
        let plain = TimelineBranch::new(
            &kinewright_project::operation_history::HistoryPool::new(
                kinewright_project::operation_history::PoolLimits::default(),
            ),
            "Agent 1",
            SEED,
            document,
        )
        .unwrap();
        assert_eq!(plain.base_revision(), SEED);
        assert_eq!(
            plain.compare().unwrap().branch_revision,
            TimelineRevision::default(),
            "new still counts edits from zero"
        );
    }
}

#[cfg(test)]
mod model_replay_tests;
