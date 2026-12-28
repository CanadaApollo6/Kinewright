//! Save a finished run's first merge beside its starting cut in one version index.
//! The caller names a task. Only the saved history and receipt supply checkpoints.
use super::{ValidatedMetadataUpdate, charge_value};
use crate::{
    bundle::{BundleError, ProjectBundle},
    bundle_records::{BranchCheckpoint, SessionId},
    orchestration_records::{self as runs, BranchBinding, RunCleanup, RunOutcome, RunPhase},
    receipts::{ReceiptLookup, ReceiptResult},
    studio_records::{
        MetadataResult, PublishSnapshot, RunId, SnapshotDescriptor, SnapshotKey, VersionId,
    },
};

fn version_ids(run: &runs::RunId) -> [VersionId; 2] {
    ["before", "after"].map(|side| VersionId(SessionId::comparison_side(&run.0, side)))
}

impl crate::editing_session::Ja1EditingSession {
    /// Only settle an interrupted save of this run's pair. The normal save
    /// path then verifies the run and looks up both versions in the settled root.
    pub fn reconcile_comparison(&mut self, run: &runs::RunId) -> Result<(), BundleError> {
        let bundle = self.active_bundle_mut()?;
        if let Some(ReceiptResult::Metadata {
            result: MetadataResult::Snapshot(key),
        }) = &bundle.pending_result
            && key.version == version_ids(run)[1]
        {
            bundle.with_person_publication(ProjectBundle::reconcile_metadata)?;
        }
        Ok(())
    }

    /// Prepare the editor's grant without publishing an issuer separately.
    /// Snapshot writes use project limits even if another run is full.
    pub fn prepare_snapshot_authority(
        &mut self,
        subject: &str,
        grant: Vec<u8>,
    ) -> Result<(crate::receipts::IssuerId, crate::bundle_records::ObjectRef), BundleError> {
        let limit = usize::try_from(self.store()?.limits().command_bytes)
            .map_err(|_| BundleError::Capacity("snapshot metadata authority"))?;
        self.prepare_metadata_authority_bounded(
            subject,
            None,
            std::borrow::Cow::Owned(grant),
            limit,
        )
    }
}

impl ProjectBundle {
    pub(super) fn stage_comparison(
        &mut self,
        run: &runs::RunId,
        task: &runs::TaskId,
        pending: &mut ValidatedMetadataUpdate,
    ) -> Result<MetadataResult, BundleError> {
        let state = self
            .orchestration_projection(run)?
            .ok_or(BundleError::HistoryChanged)?;
        let child = state
            .tasks
            .iter()
            .find(|t| t.id == *task)
            .ok_or(BundleError::HistoryChanged)?;
        let parent = state
            .tasks
            .iter()
            .find(|t| t.parent.is_none() && Some(&t.id) == child.parent.as_ref())
            .ok_or(BundleError::HistoryChanged)?;
        let origin = &parent.brief.scope.base;
        let history = self
            .store
            .latest_task_history(child)?
            .ok_or(BundleError::HistoryChanged)?;
        let (Some(merge), Some(authority)) = (history.merge_envelope, history.merge_authority)
        else {
            return Err(BundleError::HistoryChanged);
        };
        if state.run != *run
            || state.phase != RunPhase::Finished
            || state.outcome != RunOutcome::Ready
            || state.cleanup != RunCleanup::Settled
            || history.project != self.project_id
            || history.run != *run
            || history.task != *task
            || history.base != *origin
            || child.brief.scope.base != *origin
            || authority.caller.task != parent.id
            || authority.id != merge.id
            || merge.project_id != self.project_id
            || merge.target_branch != origin.branch
            || merge.expected_head.as_ref() != Some(&origin.head)
        {
            return Err(BundleError::HistoryChanged);
        }
        let (ReceiptLookup::Committed(receipt) | ReceiptLookup::Retired(receipt)) =
            self.receipt_lookup(&merge)?
        else {
            return Err(BundleError::Unsettled);
        };
        let ReceiptResult::Edit { checkpoint_ref, .. } = receipt.result else {
            return Err(BundleError::HistoryChanged);
        };
        let start = self
            .store
            .read_record::<BranchCheckpoint>(&origin.checkpoint)?;
        let end = self
            .store
            .read_record::<BranchCheckpoint>(&checkpoint_ref)?;
        if start.branch_id != origin.branch
            || start.head_id != origin.head
            || start.document_ref.sha256 != origin.document_hash
            || end.branch_id != origin.branch
            || end.head_id != receipt.head_id
            || end.predecessor.as_ref() != Some(&origin.head)
            || end.command_cut.as_ref() != Some(&merge.id)
            || end.input_manifest_ref != start.input_manifest_ref
        {
            return Err(BundleError::HistoryChanged);
        }
        let [before, after] = version_ids(run);
        let baseline = PublishSnapshot {
            version: before.clone(),
            expected_head: origin.head.clone(),
            checkpoint_ref: origin.checkpoint.clone(),
            parent_version: None,
            run_provenance: Some(RunId(run.0.clone())),
            revision_refs: vec![],
        };
        let result = PublishSnapshot {
            version: after,
            expected_head: receipt.head_id,
            checkpoint_ref,
            parent_version: Some(before),
            run_provenance: Some(RunId(run.0.clone())),
            revision_refs: vec![],
        };
        self.stage_snapshots(&result, Some(&baseline), pending)
    }

    /// Resolve an exact retry even after a restart or a lost reply. A partial pair
    /// or a conflicting version ID cannot be completed with another publication.
    pub fn saved_comparison(
        &self,
        run: &runs::RunId,
        before: &BranchBinding,
        after: &BranchBinding,
    ) -> Result<Option<[(SnapshotKey, u32); 2]>, BundleError> {
        let index = self.version_index()?;
        let [a, b] = version_ids(run).map(|id| index.snapshots.get(&id));
        let (a, b) = match (a, b) {
            (None, None) => return Ok(None),
            (Some(a), Some(b)) => (a, b),
            _ => return Err(BundleError::HistoryChanged),
        };
        if a.parent_version.is_some()
            || b.parent_version.as_ref() != Some(&a.key.version)
            || a.number.checked_add(1) != Some(b.number)
        {
            return Err(BundleError::HistoryChanged);
        }
        for (snapshot, binding) in [(a, before), (b, after)] {
            self.validate_snapshot(snapshot)?;
            if snapshot.run_provenance.as_ref().map(|id| &id.0) != Some(&run.0)
                || snapshot.checkpoint_ref != binding.checkpoint
                || snapshot.key.head != binding.head
                || snapshot.key.document_hash != binding.document_hash
            {
                return Err(BundleError::HistoryChanged);
            }
        }
        Ok(Some([(a.key.clone(), a.number), (b.key.clone(), b.number)]))
    }

    pub(super) fn stage_snapshots(
        &mut self,
        result: &PublishSnapshot,
        baseline: Option<&PublishSnapshot>,
        pending: &mut ValidatedMetadataUpdate,
    ) -> Result<MetadataResult, BundleError> {
        let original_versions = self.version_index()?;
        let _version_charge = charge_value(&self.store, &*original_versions)?;
        let mut versions = (*original_versions).clone();

        let mut last = None;
        let require_current = baseline.is_none();
        for p in baseline.into_iter().chain(std::iter::once(result)) {
            if versions.snapshots.contains_key(&p.version)
                || versions.snapshots.len() as u64 >= self.store.limits().versions
            {
                return Err(BundleError::Capacity("Studio versions"));
            }
            let checkpoint = self
                .store
                .read_record::<BranchCheckpoint>(&p.checkpoint_ref)?;
            if checkpoint.head_id != p.expected_head
                || (require_current
                    && self.checkpoint_reference(&checkpoint.branch_id)? != p.checkpoint_ref)
            {
                return Err(BundleError::HistoryChanged);
            }
            // JA-1 S6 C4: the next number in publish order.
            let number = versions
                .snapshots
                .values()
                .map(|descriptor| descriptor.number)
                .max()
                .unwrap_or(0)
                .checked_add(1)
                .ok_or(BundleError::Capacity("Studio versions"))?;
            let key = SnapshotKey {
                project: self.project_id.clone(),
                version: p.version.clone(),
                head: checkpoint.head_id.clone(),
                document_hash: checkpoint.document_ref.sha256.clone(),
                input_manifest_ref: checkpoint.input_manifest_ref.clone(),
            };
            let descriptor = SnapshotDescriptor {
                key: key.clone(),
                checkpoint_ref: p.checkpoint_ref.clone(),
                document_ref: checkpoint.document_ref.clone(),
                owner_ref: checkpoint.owner_ref.clone(),
                identity: checkpoint.identity,
                input_manifest_ref: checkpoint.input_manifest_ref.clone(),
                revision_refs: p.revision_refs.clone(),
                audit_ref: None,
                rulebook_ref: None,
                editorial_rationale_ref: None,
                review_annotations_ref: None,
                review_evidence_ref: None,
                parent_version: p.parent_version.clone(),
                run_provenance: p.run_provenance.clone(),
                number,
            };
            self.validate_snapshot(&descriptor)?;
            for r in &p.revision_refs {
                self.read_feedback(r)?;
            }
            versions.snapshots.insert(p.version.clone(), descriptor);

            last = Some(key);
        }
        let sealed = self.store.admit_record(&versions)?;
        pending.versions = Some(sealed.reference.clone());
        pending.seals.push(sealed);

        Ok(MetadataResult::Snapshot(
            last.ok_or(BundleError::HistoryChanged)?,
        ))
    }
}
