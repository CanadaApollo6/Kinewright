//! Authority for one proposed change on a Revise cut candidate.
use super::super::codex_instructions::TaskRoute;
use super::{
    BundleError, HostCommandOwner, HostError, ObjectRef, Role, RunId, TaskBrief, assignment_bytes,
    evidence_ref, policy, same_identity,
};
use crate::orchestration::orchestration_records::TaskScope;
use kinewright_core::{ClipId, Document};
use kinewright_project::{
    bundle_records::BranchCheckpoint,
    editing_session::Ja1EditingSession,
    studio_records::{FeedbackBatch, ResolveFeedback, ReviseRequest, SpatialStatus},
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
) -> Result<Option<ClipId>, HostError> {
    let batch = owner.store()?.read_record::<FeedbackBatch>(batch)?;
    let [revision] = batch.revision_refs.as_slice() else {
        return Ok(None);
    };
    let target = owner.read_feedback(revision)?.revision.anchor.target;
    if target.is_none_or(|layer| layer.occurrence_id.is_none()) {
        return Ok(None);
    }
    let mapped = match owner.resolve_feedback(
        &ResolveFeedback {
            comment_revision_ref: revision.clone(),
            candidate_checkpoint_ref: checkpoint.clone(),
            beat_map_ref: None,
        },
        None,
    ) {
        Ok(mapped) => mapped,
        // Too many matches already rules out a unique placement. Other
        // failures, including a busy history reader, must reach the caller.
        Err(BundleError::Capacity("feedback mapping candidates")) => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    Ok(mapped
        .same_placement()
        .filter(|p| p.same_source_range && mapped.resolution.spatial == SpatialStatus::Exact)
        .map(|p| p.clip))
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
        if parent.role != Role::Director
            || child.role != Role::Colour
            || child.scope.base != parent.scope.base
            || child.inputs != parent.inputs
            || child.assignment != parent.assignment
            || child.script != parent.script
            || parent.script != parent.plan
            || child.plan != parent.plan
        {
            return Ok(false);
        }
        let owner = self.owner()?;
        let index = owner.feedback_index()?;
        let consumer = same_identity(run)?;
        let Some(submitted) = index
            .batches
            .values()
            .find(|s| s.consumed_by.as_ref() == Some(&consumer))
        else {
            return Ok(false);
        };
        let request = &submitted.request;
        let batch = &submitted.batch_ref;
        if parent.assignment != evidence_ref(&assignment_bytes(request)?)
            || parent.plan != evidence_ref(&plan_bytes(request, batch, Some(&child.scope))?)
        {
            return Ok(false);
        }
        let base = &parent.scope.base;
        let store = owner.store()?;
        let checkpoint = store.read_record::<BranchCheckpoint>(&base.checkpoint)?;
        let document = store.read_record::<Document>(&checkpoint.document_ref)?;
        let offer = selected_shot(owner, batch, &base.checkpoint)?
            .and_then(|clip| policy::exposure_scope(&document, base, clip));
        Ok(offer.as_ref() == Some(&child.scope))
    }
}
