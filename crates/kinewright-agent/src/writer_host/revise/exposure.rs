//! Authority for one proposed change on a Revise cut candidate.
use super::super::{
    ExposureProposal, ExposureVersions, RunViewPage, codex_instructions::TaskRoute,
};
use super::{
    HostCommandOwner, HostError, ObjectRef, Role, RunId, TaskBrief, assignment_bytes, evidence_ref,
    policy, same_identity,
};
use crate::orchestration::orchestration_records::{
    AttemptOutcome, MergeTask, OrchestrationCommand, OrchestrationPayload, RunCleanup, RunOutcome,
    RunPhase, RunProjection, TaskId, TaskRecord, TaskScope, TaskState, task_command_digest,
};
use kinewright_core::{ClipId, Document, JournalCommand, Operation, ParamValue, apply_batch};
use kinewright_project::{
    bundle::BundleError,
    bundle_records::BranchCheckpoint,
    editing_session::Ja1EditingSession,
    feedback_mapping::MappedFrame,
    receipts::ReceiptLookup,
    storage_budget::StorageReservation,
    studio_records::{
        FeedbackBatch, MetadataChange, MetadataScope, MetadataUpdate, ResolveFeedback,
        ReviseRequest, SpatialStatus,
    },
};

pub(super) fn plan_bytes(
    request: &ReviseRequest,
    batch: &ObjectRef,
    scope: Option<&TaskScope>,
) -> Result<Vec<u8>, HostError> {
    let mut plan = serde_json::json!({
        "kind":"revise_cut_plan","batch_id":request.batch_id,"batch_ref":batch,
    });
    if let Some(scope) = scope {
        // A child can read the plan as evidence. Keep the target itself
        // behind the prompt's live scope, location and capacity checks.
        plan["exposure_scope_sha256"] = scope_digest(scope)?.into();
    }
    Ok(serde_json::to_vec(&plan)?)
}

fn scope_digest(scope: &TaskScope) -> Result<String, HostError> {
    Ok(kinewright_media::sha256_bytes(&serde_json::to_vec(scope)?))
}

pub(super) fn selected_shot(
    owner: &Ja1EditingSession,
    batch: &ObjectRef,
    checkpoint: &ObjectRef,
) -> Result<Option<MappedFrame>, HostError> {
    let batch = owner.store()?.read_record::<FeedbackBatch>(batch)?;
    let [revision] = batch.revision_refs.as_slice() else {
        return Ok(None);
    };
    let target = owner.read_feedback(revision)?.revision.anchor.target;
    if target.is_none_or(|layer| layer.occurrence_id.is_none()) {
        return Ok(None);
    }
    let Some(mapped) = super::resolve_submitted_note(
        owner,
        &ResolveFeedback {
            comment_revision_ref: revision.clone(),
            candidate_checkpoint_ref: checkpoint.clone(),
            beat_map_ref: None,
        },
    )?
    else {
        return Ok(None);
    };
    let [target] = mapped.candidates.as_slice() else {
        return Ok(None);
    };
    Ok(mapped
        .same_placement()
        .filter(|p| p.same_source_range && mapped.resolution.spatial == SpatialStatus::Exact)
        .map(|_| target.clone()))
}

struct ExposureAssignment {
    target: MappedFrame,
    document: StorageReservation<Document>,
}

fn has_exposure_task(state: &RunProjection) -> bool {
    state.tasks.iter().any(|task| {
        task.brief.role == Role::Colour
            && task.brief.scope.operations.contains(policy::NOTE_EXPOSURE)
    })
}

impl RunViewPage {
    /// A reason to offer a check. Only the saved merge proves a change.
    #[must_use]
    pub fn has_exposure_task(&self) -> bool {
        has_exposure_task(&self.projection)
    }
}

impl HostCommandOwner {
    pub(in crate::writer_host) fn task_route(
        &self,
        brief: &TaskBrief,
    ) -> Result<TaskRoute, HostError> {
        let special = match brief.role {
            Role::Director => self.exposure_digest(brief)?.is_some(),
            Role::Colour => brief.scope.operations.contains(policy::NOTE_EXPOSURE),
            _ => false,
        };
        Ok(if special {
            TaskRoute::Exposure
        } else {
            TaskRoute::Ordinary
        })
    }

    fn exposure_digest(&self, brief: &TaskBrief) -> Result<Option<String>, HostError> {
        if brief.plan != brief.script {
            return Ok(None);
        }
        let bytes = self.owner()?.store()?.read_evidence(&brief.plan)?;
        let Ok(plan) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            return Ok(None);
        };
        Ok(if plan["kind"] == "revise_cut_plan" {
            plan["exposure_scope_sha256"].as_str().map(str::to_owned)
        } else {
            None
        })
    }

    pub(in crate::writer_host) fn exposure_offer(
        &self,
        brief: &TaskBrief,
        doc: &Document,
        clip: ClipId,
    ) -> Result<Option<TaskScope>, HostError> {
        let Some(offer) = policy::exposure_scope(doc, &brief.scope.base, clip) else {
            return Ok(None);
        };
        Ok((self.exposure_digest(brief)? == Some(scope_digest(&offer)?)).then_some(offer))
    }

    // Rebuild from the consumed batch and immutable root checkpoint. Neither
    // the prompt nor a scope supplied by the Director proves the selection.
    pub(in crate::writer_host) fn exposure_assignment(
        &self,
        run: &RunId,
        parent: &TaskBrief,
        child: &TaskBrief,
    ) -> Result<bool, HostError> {
        Ok(self.exposure_target(run, parent, child)?.is_some())
    }

    fn exposure_target(
        &self,
        run: &RunId,
        parent: &TaskBrief,
        child: &TaskBrief,
    ) -> Result<Option<ExposureAssignment>, HostError> {
        if parent.role != Role::Director
            || child.role != Role::Colour
            || child.scope.base != parent.scope.base
            || child.inputs != parent.inputs
            || child.assignment != parent.assignment
            || child.script != parent.script
            || parent.script != parent.plan
            || child.plan != parent.plan
        {
            return Ok(None);
        }
        let owner = self.owner()?;
        let index = owner.feedback_index()?;
        let consumer = same_identity(run)?;
        let mut batches = index
            .batches
            .values()
            .filter(|s| s.consumed_by.as_ref() == Some(&consumer));
        let (Some(submitted), None) = (batches.next(), batches.next()) else {
            return Ok(None);
        };
        let request = &submitted.request;
        let batch = &submitted.batch_ref;
        if parent.assignment != evidence_ref(&assignment_bytes(request)?)
            || parent.plan != evidence_ref(&plan_bytes(request, batch, Some(&child.scope))?)
        {
            return Ok(None);
        }
        let base = &parent.scope.base;
        let store = owner.store()?;
        let checkpoint = store.read_record::<BranchCheckpoint>(&base.checkpoint)?;
        if checkpoint.branch_id != base.branch
            || checkpoint.head_id != base.head
            || checkpoint.document_ref.sha256 != base.document_hash
            || checkpoint.input_manifest_ref != parent.inputs
        {
            return Ok(None);
        }
        let Some(target) = selected_shot(owner, batch, &base.checkpoint)? else {
            return Ok(None);
        };
        let document = store.read_record::<Document>(&checkpoint.document_ref)?;
        let offer = policy::exposure_scope(&document, base, target.clip);
        Ok((offer.as_ref() == Some(&child.scope))
            .then_some(ExposureAssignment { target, document }))
    }

    pub(in crate::writer_host) fn read_exposure_proposal(
        &self,
        run: &RunId,
    ) -> Result<Option<ExposureProposal>, HostError> {
        Ok(self
            .verified_exposure(run, false)?
            .map(|(proposal, _)| proposal))
    }

    pub(in crate::writer_host) fn save_exposure_versions(
        &mut self,
        index: usize,
        run: &RunId,
    ) -> Result<Option<ExposureVersions>, HostError> {
        if self.hooks.pending.is_none() {
            self.owner_mut()?.reconcile_comparison(run)?;
        }
        let Some((proposal, task)) = self.verified_exposure(run, true)? else {
            return Ok(None);
        };
        let lookup = |host: &Self| {
            host.owner()?
                .review_bundle()?
                .saved_comparison(run, &proposal.baseline, &proposal.result)
                .map_err(HostError::from)
        };
        let [(before, before_number), (after, after_number)] = if let Some(pair) = lookup(self)? {
            pair
        } else {
            let issuer = self.prepare_snapshot_metadata(index)?;
            let update = MetadataUpdate {
                expected_root_generation: issuer.root_generation,
                change: MetadataChange::PublishComparison {
                    run: run.clone(),
                    task,
                },
            };
            let receipt = self.owner_mut()?.metadata_command(
                &issuer.envelope,
                MetadataScope::Snapshot,
                &update,
            )?;
            if !matches!(
                receipt,
                ReceiptLookup::Committed(_) | ReceiptLookup::Retired(_)
            ) {
                return Err(BundleError::Unsettled.into());
            }
            lookup(self)?.ok_or(BundleError::Unsettled)?
        };
        Ok(Some(ExposureVersions {
            before,
            after,
            before_number,
            after_number,
            frame: proposal.frame,
        }))
    }

    fn verified_exposure(
        &self,
        run: &RunId,
        require_finished: bool,
    ) -> Result<Option<(ExposureProposal, TaskId)>, HostError> {
        let owner = self.owner()?;
        let Some(state) = owner.orchestration_projection(run)? else {
            return Ok(None);
        };
        if state.run != *run
            || (require_finished
                && (state.outcome != RunOutcome::Ready
                    || state.phase != RunPhase::Finished
                    || state.cleanup != RunCleanup::Settled))
            || !matches!(state.outcome, RunOutcome::Pending | RunOutcome::Ready)
            || state.tasks.iter().filter(|t| t.parent.is_none()).count() != 1
            || !has_exposure_task(&state)
        {
            return Ok(None);
        }
        let chain = match self.run_candidate_chain(&state) {
            Err(HostError::Refused(reason))
                if matches!(reason.code.as_str(), "task_scope" | "task_history") =>
            {
                return Ok(None);
            }
            other => other?,
        };
        // The grant is for the original cut. Only its immediate successor can qualify.
        let [origin, merged, ..] = chain.as_slice() else {
            return Ok(None);
        };
        let (Some(parent), Some(child)) = (origin.task, merged.task) else {
            return Ok(None);
        };
        if child.parent.as_ref() != Some(&parent.id)
            || !child.brief.scope.operations.contains(policy::NOTE_EXPOSURE)
        {
            return Ok(None);
        }
        let Some(edits) = self.exposure_edits(&state, parent, child)? else {
            return Ok(None);
        };
        let [Operation::AddEffect { clip, effect }] = edits.as_slice() else {
            return Ok(None);
        };
        let Some(ParamValue::Integer(value)) = effect.parameters.get("exposure_milli_stops") else {
            return Ok(None);
        };
        let Some(assignment) = self.exposure_target(run, &parent.brief, &child.brief)? else {
            return Ok(None);
        };
        let policy = policy::TaskPolicy {
            role: child.brief.role,
            scope: child.brief.scope.clone(),
        };
        if *clip != assignment.target.clip
            || policy.validate_batch(&assignment.document, &edits).is_err()
        {
            return Ok(None);
        }
        let store = owner.store()?;
        let result = store.read_record::<BranchCheckpoint>(&merged.binding.checkpoint)?;
        if result.input_manifest_ref != child.brief.inputs {
            return Ok(None);
        }
        let manifest = store.read_input_manifest(&result.input_manifest_ref)?;
        if (manifest.project_id.clone(), manifest.session_id.clone()) != store.input_owner() {
            return Ok(None);
        }
        let mut replay = (*assignment.document).clone();
        if apply_batch(&mut replay, &edits).is_err()
            || replay != *store.read_record::<Document>(&result.document_ref)?
        {
            return Ok(None);
        }
        Ok(Some((
            ExposureProposal {
                baseline: origin.binding.clone(),
                result: merged.binding.clone(),
                clip: *clip,
                frame: assignment.target.frame,
                exposure_milli_stops: *value,
            },
            child.id.clone(),
        )))
    }

    fn exposure_edits(
        &self,
        state: &RunProjection,
        parent: &TaskRecord,
        child: &TaskRecord,
    ) -> Result<Option<Vec<Operation>>, HostError> {
        let TaskState::Terminal(reference) = &child.state else {
            return Ok(None);
        };
        let Some(history) = self.saved_task_history(state, &child.id)? else {
            return Ok(None);
        };
        let (Some(authority), Some(envelope)) = (history.merge_authority, history.merge_envelope)
        else {
            return Ok(None);
        };
        let merge = OrchestrationCommand::MergeTask(MergeTask {
            task: child.id.clone(),
            target: history.base.clone(),
            result: reference.clone(),
        });
        if authority.caller.task != parent.id
            || authority.id != envelope.id
            || task_command_digest(&merge) != Ok(authority.digest)
            || !state.results.contains(reference)
        {
            return Ok(None);
        }
        let Some(JournalCommand::DoBatch(edits)) = envelope.command else {
            return Ok(None);
        };
        let record = self.owner()?.store()?.read_run_record(reference)?;
        let OrchestrationPayload::Result(result) = record.payload else {
            return Ok(None);
        };
        if result.outcome != AttemptOutcome::Completed
            || result.base.as_ref() != Some(&history.base)
            || result.head.as_ref() != Some(&history.source)
            || result.delta_ref != Some(evidence_ref(&serde_json::to_vec(&edits)?))
        {
            return Ok(None);
        }
        Ok(Some(edits))
    }
}
