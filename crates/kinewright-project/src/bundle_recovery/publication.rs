//! Session-local verified identities supply costs, never current-branch membership.
use super::{
    account_graph_storage, check_encoded_record, compare_declared_edges, compare_edges,
    decoded_reservations, inspect_checkpoints, read_record, validate_archived_root,
    validate_evidence, validate_manifest_apis, walk,
};
use crate::{
    bundle::{BundleError, BundleWriteAdmission},
    bundle_records::{BranchCheckpoint, BranchId, ObjectRef, RecordKind},
    namespace::ProjectNamespace,
    owned_inputs::OwnedInputManifest,
    storage_budget::{StorageLimits, StorageReservation, StorageUsage},
    store::{BundleRecord, ProjectStore, StoreManifest},
};
use kinewright_core::Document;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

#[derive(Default)]
pub(crate) struct VerifiedIdentityMemo {
    profile: Option<StorageLimits>,
    owners: BTreeMap<ObjectRef, OwnerProof>,
    pub(super) readings: BTreeMap<ObjectRef, super::readings::Proof>,
    records: BTreeMap<ObjectRef, RecordCost>,
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct OwnerProof {
    pub identity: crate::operation_history::SnapshotIdentity,
    pub position: kinewright_core::undo::CommandKey,
    pub sizing: crate::operation_history::CreationSizing,
    pub document: ProjectionRef,
}
#[derive(Debug, Clone, Copy)]
pub(crate) struct ProjectionRef {
    sha256: [u8; 64],
    bytes: u64,
    kind: RecordKind,
}
impl ProjectionRef {
    pub(crate) fn new(reference: &ObjectRef) -> Result<Self, BundleError> {
        reference.validate()?;
        Ok(Self {
            sha256: reference
                .sha256
                .as_bytes()
                .try_into()
                .map_err(|_| BundleError::Corrupt("projection hash".into()))?,
            bytes: reference.byte_length,
            kind: reference.record_kind,
        })
    }
    pub(crate) fn matches(self, reference: &ObjectRef) -> bool {
        self.sha256.as_slice() == reference.sha256.as_bytes()
            && self.bytes == reference.byte_length
            && self.kind == reference.record_kind
    }
}
struct RecordCost {
    decoded: u64,
    fields: Option<BTreeSet<String>>,
    dependencies: Vec<ObjectRef>,
    inventory_dependencies: Vec<ObjectRef>,
    run_ownership: Option<VerifiedRunOwnership>,
}
impl RecordCost {
    fn read<T: BundleRecord>(
        &self,
        reference: &ObjectRef,
        usage: &Arc<Mutex<StorageUsage>>,
        fields: &mut BTreeSet<String>,
        manifest: &StoreManifest,
        limits: &StorageLimits,
    ) -> Result<StorageReservation, BundleError> {
        if reference.record_kind != T::KIND {
            return Err(BundleError::Corrupt("memo record kind".into()));
        }
        compare_declared_edges(
            reference,
            &self.dependencies,
            &self.inventory_dependencies,
            manifest,
        )?;
        fields.extend(self.fields.iter().flatten().cloned());
        model_record_read(reference, self.decoded, usage, limits)
    }
    fn read_run(
        &self,
        reference: &ObjectRef,
        usage: &Arc<Mutex<StorageUsage>>,
        fields: &mut BTreeSet<String>,
        manifest: &StoreManifest,
        limits: &StorageLimits,
        base: Option<(&ObjectRef, &Self)>,
    ) -> Result<(), BundleError> {
        let _current = self.read::<crate::orchestration_commit::RegisteredRunIndex>(
            reference, usage, fields, manifest, limits,
        )?;
        if let Some((reference, cost)) = base {
            // Cold ownership validation holds the current record while reading
            // its base. Both decoded reservations must overlap on a memo hit too.
            drop(model_record_read(reference, cost.decoded, usage, limits)?);
        }
        Ok(())
    }
}
/// Immutable record validation may be reused; membership belongs to this root.
struct VerifiedRunOwnership {
    base: Option<ObjectRef>,
}
impl VerifiedIdentityMemo {
    pub(crate) fn owner_proof(&self, reference: &ObjectRef) -> Option<OwnerProof> {
        self.owners.get(reference).copied()
    }
    pub(crate) fn remember_owner(
        &mut self,
        reference: ObjectRef,
        proof: OwnerProof,
        limits: &StorageLimits,
    ) {
        self.bind(limits);
        if (self.owners.len() as u64) < limits.objects || self.owners.contains_key(&reference) {
            self.owners.insert(reference, proof);
        }
    }
    pub(super) fn verify_identity(
        &mut self,
        namespace: &ProjectNamespace,
        reference: &ObjectRef,
        usage: &Arc<Mutex<StorageUsage>>,
        limits: &StorageLimits,
    ) -> Result<(), BundleError> {
        self.bind(limits);
        if self.records.contains_key(reference) {
            drop(StorageReservation::reserve(
                usage,
                limits,
                0,
                1 << 20,
                false,
                u64::MAX,
            )?);
        } else {
            ProjectStore::verify_in_namespace(namespace, reference, usage, limits)?;
            if reference.record_kind.is_owned_bytes()
                && (self.records.len() as u64) < limits.objects
            {
                self.records.insert(
                    reference.clone(),
                    RecordCost {
                        decoded: 0,
                        fields: Some(BTreeSet::new()),
                        dependencies: vec![],
                        inventory_dependencies: vec![],
                        run_ownership: None,
                    },
                );
            }
        }
        Ok(())
    }
    pub(crate) fn clear(&mut self) {
        self.records.clear();
        self.readings.clear();
        // Semantic owner proofs depend on immutable content, not the raw-read
        // memo or a storage profile. Keep these fixed-size facts until GC.
        self.profile = None;
    }
    fn bind(&mut self, limits: &StorageLimits) {
        if self.profile.as_ref() != Some(limits) {
            self.clear();
            self.profile = Some(limits.clone());
        }
    }
    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn misbind_probe(&mut self, reference: &ObjectRef, wrong: ObjectRef) {
        if let Some(cost) = self.records.remove(reference) {
            self.records.insert(wrong.clone(), cost);
        }
        if let Some(proof) = self.owners.remove(reference) {
            self.owners.insert(wrong, proof);
        }
    }
    pub(crate) fn forget(&mut self, reference: &ObjectRef) {
        self.records.remove(reference);
        self.owners.remove(reference);
        self.readings.remove(reference);
    }
    pub(crate) fn retain(&mut self, references: &BTreeSet<ObjectRef>) {
        self.readings
            .retain(|reference, _| references.contains(reference));
        self.records
            .retain(|reference, _| references.contains(reference));
        self.owners
            .retain(|reference, _| references.contains(reference));
    }
    pub(crate) fn remember<T: BundleRecord>(
        &mut self,
        reference: &ObjectRef,
        record: &T,
        decoded: u64,
        fields: Option<BTreeSet<String>>,
        limits: &StorageLimits,
    ) {
        // Root traversal controls are interpreted on each admission. Immutable
        // payload facts are memoized; their current-root membership is not.
        if matches!(
            reference.record_kind,
            RecordKind::BranchIndex
                | RecordKind::BranchCheckpoint
                | RecordKind::InputManifest
                | RecordKind::InputChunkTable
                | RecordKind::StoreManifest
                | RecordKind::RootCheckpoint
        ) {
            return;
        }
        self.bind(limits);
        if !self.records.contains_key(reference) && self.records.len() as u64 >= limits.objects {
            return; // A bounded cache miss always takes the exact reader path.
        }
        let needs_fields = matches!(
            reference.record_kind,
            RecordKind::Document | RecordKind::SpecialistBase
        );
        let mut prior = self.records.remove(reference);
        self.records.insert(
            reference.clone(),
            RecordCost {
                decoded,
                fields: fields
                    .or_else(|| prior.as_mut().and_then(|prior| prior.fields.take()))
                    .or_else(|| (!needs_fields).then(BTreeSet::new)),
                dependencies: record.dependencies(),
                inventory_dependencies: record.inventory_dependencies(),
                run_ownership: prior.and_then(|prior| prior.run_ownership),
            },
        );
    }
    pub(crate) fn remember_raw(
        &mut self,
        reference: &ObjectRef,
        decoded: u64,
        fields: BTreeSet<String>,
        dependencies: Vec<ObjectRef>,
        inventory_dependencies: Vec<ObjectRef>,
        limits: &StorageLimits,
    ) {
        self.bind(limits);
        if self.records.contains_key(reference) || (self.records.len() as u64) < limits.objects {
            let prior = self.records.remove(reference);
            let run_ownership = prior.and_then(|cost| cost.run_ownership);
            self.records.insert(
                reference.clone(),
                RecordCost {
                    decoded,
                    fields: Some(fields),
                    dependencies,
                    inventory_dependencies,
                    run_ownership,
                },
            );
        }
    }
    pub(crate) fn cached_fields(
        &mut self,
        reference: &ObjectRef,
        limits: &StorageLimits,
    ) -> Option<BTreeSet<String>> {
        self.bind(limits);
        self.records
            .get(reference)
            .and_then(|cost| cost.fields.clone())
    }
    pub(crate) fn remember_fields(
        &mut self,
        reference: &ObjectRef,
        fields: &BTreeSet<String>,
        limits: &StorageLimits,
    ) {
        self.bind(limits);
        if let Some(cost) = self.records.get_mut(reference) {
            cost.fields = Some(fields.clone());
        }
    }
    fn read<T: BundleRecord>(
        &mut self,
        namespace: &ProjectNamespace,
        reference: &ObjectRef,
        usage: &Arc<Mutex<StorageUsage>>,
        fields: &mut BTreeSet<String>,
        manifest: &StoreManifest,
        limits: &StorageLimits,
    ) -> Result<StorageReservation, BundleError> {
        self.bind(limits);
        if let Some(cost) = self.records.get(reference)
            && cost.fields.is_some()
        {
            let value = cost.read::<T>(reference, usage, fields, manifest, limits)?;
            #[cfg(any(test, feature = "test-util"))]
            crate::namespace::note("publication_memo_hit", &namespace.identity().resolved_root);
            return Ok(value);
        }
        #[cfg(any(test, feature = "test-util"))]
        crate::namespace::note("publication_memo_miss", &namespace.identity().resolved_root);
        let mut observed = BTreeSet::new();
        let value = read_record::<T>(namespace, reference, usage, &mut observed, limits)?;
        compare_edges(reference, &*value, manifest)?;
        self.remember(
            reference,
            &*value,
            value.decoded_charge(),
            Some(observed.clone()),
            limits,
        );
        fields.extend(observed);
        Ok(value.map(|_| ()))
    }
}

/// Reproduce the reader's encoded, hash-working, preflight, raw/typed and retained charges.
/// No decoded payload is retained in the memo or in these operation-local model reservations.
pub(super) fn model_record_read(
    reference: &ObjectRef,
    decoded: u64,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
) -> Result<StorageReservation, BundleError> {
    check_encoded_record(reference, limits)?;
    let _encoded =
        StorageReservation::reserve(usage, limits, 0, reference.byte_length, false, u64::MAX)?;
    drop(StorageReservation::reserve(
        usage,
        limits,
        0,
        1 << 20,
        false,
        u64::MAX,
    )?);
    drop(StorageReservation::reserve(
        usage,
        limits,
        0,
        limits.decoded_record_bytes,
        false,
        u64::MAX,
    )?);
    let (value, shadow) = decoded_reservations(decoded, reference.record_kind, usage, limits)?;
    drop(shadow);
    Ok(value)
}

#[allow(
    clippy::too_many_lines,
    reason = "the reader's ordered current and archived checkpoint accounting schedule"
)]
pub(super) fn validate(
    namespace: &ProjectNamespace,
    bytes: &[u8],
    limits: &StorageLimits,
    memo: &mut VerifiedIdentityMemo,
    pool: &crate::operation_history::HistoryPool,
) -> Result<(), BundleError> {
    limits.validate()?;
    let admission = BundleWriteAdmission::from_bytes_with_limits(
        Some(namespace.identity().resolved_root.clone()),
        bytes.to_vec(),
        Arc::new(Mutex::new(StorageUsage::default())),
        limits,
    )?;
    admission.require_supported()?;
    let root = admission
        .data
        .file
        .as_ref()
        .and_then(|f| f.studio.as_ref())
        .ok_or_else(|| BundleError::Unsupported("not a Studio bundle".into()))?;
    let usage = &admission.data.usage;
    let mut fields = admission.data.inventory.required_fields.clone();
    let manifest = read_record::<StoreManifest>(
        namespace,
        &root.store_manifest_ref,
        usage,
        &mut BTreeSet::new(),
        limits,
    )?;
    if manifest.project_id.as_ref() != Some(&root.project_id)
        || manifest.session_id.is_some()
        || manifest.generation != root.generation
    {
        return Err(BundleError::Corrupt("publication store binding".into()));
    }
    validate_manifest_apis(&manifest, root.manual_switch_generation)?;
    account_graph_storage(namespace, &admission, &manifest, limits, Some(memo))?;
    let mut objects: BTreeMap<_, _> = manifest
        .objects
        .iter()
        .map(|r| (r.sha256.clone(), r.clone()))
        .collect();
    if objects.len() != manifest.objects.len()
        || objects
            .insert(
                root.store_manifest_ref.sha256.clone(),
                root.store_manifest_ref.clone(),
            )
            .is_some()
        || manifest.dependencies.len() != manifest.objects.len()
        || manifest
            .inventory_dependencies
            .keys()
            .any(|h| !objects.contains_key(h))
    {
        return Err(BundleError::Corrupt(
            "publication object declarations".into(),
        ));
    }
    let kinds: BTreeSet<_> = objects.values().map(|r| r.record_kind).collect();
    if kinds != manifest.required_kinds {
        return Err(BundleError::Unsupported(
            "publication kind inventory".into(),
        ));
    }
    let mut found = BTreeSet::new();
    let mut visited = BTreeSet::new();
    for reference in root.references() {
        walk(
            &reference,
            &objects,
            &manifest,
            &mut visited,
            &mut BTreeSet::new(),
            &mut found,
            true,
            0,
            limits,
        )?;
    }
    if found.len() != objects.len() {
        return Err(BundleError::Corrupt(
            "unreachable publication object".into(),
        ));
    }
    // Cache pruning is bounded by the exact candidate plus its independently retained inventory.
    let retained: BTreeSet<_> = objects.into_values().collect();
    memo.retain(&retained);
    #[cfg(any(test, feature = "test-util"))]
    let _initially_verified: BTreeSet<_> = memo.records.keys().cloned().collect();
    let mut checkpoints = BTreeMap::new();
    let mut indexes = BTreeMap::new();
    let mut inputs = Vec::new();
    let mut tables = BTreeMap::new();
    for reference in &manifest.objects {
        macro_rules! payload {
            ($ty:ty) => {
                drop(memo.read::<$ty>(
                    namespace,
                    reference,
                    usage,
                    &mut fields,
                    &manifest,
                    limits,
                )?);
            };
        }
        macro_rules! control {
            ($ty:ty) => {{
                let value = read_record::<$ty>(namespace, reference, usage, &mut fields, limits)?;
                compare_edges(reference, &*value, &manifest)?;
                value
            }};
        }
        match reference.record_kind {
            RecordKind::TakeMap => {
                payload!(crate::take_choice::TakeMap);
            }
            RecordKind::TakeEvidence => {
                payload!(crate::take_choice::TakeEvidence);
            }
            RecordKind::VersionIndex => {
                control!(crate::studio_records::VersionIndex);
            }
            RecordKind::EditorialAudit => {
                control!(crate::editorial::EditorialAudit);
            }
            RecordKind::EditorialRationale => {
                control!(crate::editorial::EditorialRationale);
            }
            RecordKind::RulebookRevision => {
                control!(crate::editorial::RulebookRevision);
            }
            RecordKind::RulebookProposal => {
                control!(crate::editorial::RulebookProposal);
            }
            RecordKind::ReviewAnnotations => {
                control!(crate::review_job::StoredReviewAnnotations);
            }
            RecordKind::ReviewExpectations => {
                control!(crate::review_job::StoredReviewExpectations);
            }
            RecordKind::ReviewRequest => {
                control!(crate::review_job::ReviewRequest);
            }
            RecordKind::ReviewJob => {
                control!(crate::review_job::ReviewJob);
            }
            RecordKind::ReviewArtifact => {
                control!(crate::review_job::ReviewArtifact);
            }
            RecordKind::ReviewEvidence => {
                control!(crate::review_job::ReviewEvidence);
            }
            RecordKind::ReviewReceipt => {
                control!(crate::review_job::ReviewReceipt);
            }
            RecordKind::FeedbackIndex => {
                control!(crate::studio_records::FeedbackIndex);
            }
            RecordKind::FeedbackRevision => {
                control!(crate::studio_records::FeedbackRevision);
            }
            RecordKind::FeedbackBatch => {
                control!(crate::studio_records::FeedbackBatch);
            }
            RecordKind::RunIndex => {
                memo.bind(limits);
                if let Some(cost) = memo.records.get(reference)
                    && cost.fields.is_some()
                    && let Some(ownership) = &cost.run_ownership
                    && ownership.base.as_ref().is_none_or(|base| {
                        memo.records
                            .get(base)
                            .is_some_and(|cost| cost.fields.is_some())
                    })
                {
                    if ownership
                        .base
                        .as_ref()
                        .is_some_and(|base| !retained.contains(base))
                    {
                        return Err(BundleError::Corrupt("unretained run ownership base".into()));
                    }
                    // Cost/edges come from the same immutable identity. The flat
                    // root index and ordered cut/successor checks still run below.
                    cost.read_run(
                        reference,
                        usage,
                        &mut fields,
                        &manifest,
                        limits,
                        ownership
                            .base
                            .as_ref()
                            .map(|base| (base, &memo.records[base])),
                    )?;
                    #[cfg(any(test, feature = "test-util"))]
                    crate::namespace::note(
                        "run_ownership_memo_hit",
                        &namespace.identity().resolved_root,
                    );
                } else {
                    let mut observed = BTreeSet::new();
                    let value = read_record::<crate::orchestration_commit::RegisteredRunIndex>(
                        namespace,
                        reference,
                        usage,
                        &mut observed,
                        limits,
                    )?;
                    compare_edges(reference, &*value, &manifest)?;
                    fields.extend(observed.iter().cloned());
                    super::validate_run_record_ownership(
                        namespace,
                        &value,
                        |base| retained.contains(base),
                        usage,
                        limits,
                    )?;
                    if let crate::orchestration_commit::RegisteredRunIndex::Record(record) = &*value
                    {
                        memo.remember(
                            reference,
                            &*value,
                            value.decoded_charge(),
                            Some(observed),
                            limits,
                        );
                        if let Some(cost) = memo.records.get_mut(reference) {
                            cost.run_ownership = Some(VerifiedRunOwnership {
                                // Keep an identity, never a copy of the projection.
                                base: match &record.retention {
                                    crate::orchestration_retention::Retention::Complete => None,
                                    crate::orchestration_retention::Retention::Introduced {
                                        base,
                                        ..
                                    } => base.clone(),
                                },
                            });
                        }
                    }
                }
            }
            RecordKind::RunSnapshot => {
                control!(crate::studio_records::RunSnapshotRecord);
            }
            RecordKind::RunEventSegment => {
                control!(crate::studio_records::RunEventSegment);
            }
            RecordKind::RunEffect => {
                control!(crate::studio_records::RunEffectRecord);
            }
            RecordKind::RunRequest => {
                control!(crate::studio_records::RunRequestRecord);
            }
            RecordKind::RunDelivery => {
                control!(crate::studio_records::RunDeliveryRecord);
            }
            RecordKind::RunResult => {
                control!(crate::studio_records::RunResultRecord);
            }
            RecordKind::RunUsage => {
                control!(crate::studio_records::RunUsageRecord);
            }
            RecordKind::Document => {
                payload!(Document);
            }
            RecordKind::OperationHistory => {
                payload!(crate::operation_history::StoredOwnerRecord);
            }
            RecordKind::SpecialistBase => {
                payload!(crate::bundle_records::SpecialistBaseRecord);
            }
            RecordKind::ReceiptIndex => {
                let value = control!(crate::receipts::ReceiptLedger);
                super::validate_receipt_bindings(
                    namespace,
                    &value,
                    &manifest,
                    usage,
                    &mut fields,
                    limits,
                    memo,
                )?;
            }
            RecordKind::IssuerState => {
                payload!(BTreeMap<crate::receipts::IssuerId, crate::receipts::IssuerState>);
            }
            RecordKind::BranchCheckpoint => {
                checkpoints.insert(reference.sha256.clone(), control!(BranchCheckpoint));
            }
            RecordKind::BranchIndex => {
                indexes.insert(
                    reference.sha256.clone(),
                    control!(BTreeMap<BranchId, ObjectRef>),
                );
            }
            RecordKind::InputManifest => {
                inputs.push(control!(OwnedInputManifest));
            }
            RecordKind::InputChunkTable => {
                let value = control!(crate::owned_inputs::InputChunkTable);
                let _encoded = StorageReservation::reserve(
                    usage,
                    limits,
                    0,
                    reference.byte_length,
                    false,
                    u64::MAX,
                )?;
                let canonical =
                    serde_json::to_vec(&*value).map_err(|e| BundleError::Corrupt(e.to_string()))?;
                if canonical.len() as u64 != reference.byte_length
                    || kinewright_media::sha256_bytes(&canonical) != reference.sha256
                {
                    return Err(BundleError::Corrupt("noncanonical chunk table".into()));
                }
                tables.insert(reference.clone(), value);
            }
            RecordKind::StoreManifest => {
                let value = control!(StoreManifest);
                validate_manifest_apis(&value, 0)?;
            }
            RecordKind::RootCheckpoint => {
                validate_archived_root(
                    namespace,
                    reference,
                    usage,
                    &mut fields,
                    &manifest,
                    limits,
                )?;
            }
            RecordKind::OwnedEvidence => {
                validate_evidence(namespace, reference, usage, &manifest, limits)?;
            }
            kind if kind.is_owned_bytes() => {
                memo.verify_identity(namespace, reference, usage, limits)?;
            }
            _ => return Err(BundleError::Unsupported("inactive record producer".into())),
        }
    }
    for input in &inputs {
        for entry in &input.entries {
            if entry.object.record_kind == RecordKind::OwnedMedia {
                tables
                    .get(entry.chunk_table_ref()?)
                    .ok_or_else(|| BundleError::Corrupt("missing bound chunk table".into()))?
                    .validate_binding(&entry.object, limits)?;
            }
        }
    }
    super::readings::validate_retained(namespace, root, &manifest, usage, limits, memo)?;
    super::validate_studio_records(namespace, root, usage, limits)?;
    if fields != manifest.required_fields {
        return Err(BundleError::Unsupported(
            "raw field inventory differs from declaration".into(),
        ));
    }
    let index = indexes
        .get(&root.branch_index_ref.sha256)
        .ok_or_else(|| BundleError::Corrupt("missing branch index".into()))?;
    let candidates: Vec<_> = index
        .keys()
        .filter(|id| **id != root.manual_branch_id)
        .cloned()
        .collect();
    if candidates != root.candidate_branch_ids || !index.contains_key(&root.manual_branch_id) {
        return Err(BundleError::Corrupt(
            "candidate branch inventory mismatch".into(),
        ));
    }
    let inspect = |_: &BranchId, checkpoint: StorageReservation<BranchCheckpoint>, _: bool| {
        let proof = if let Some(proof) = memo.owners.get(&checkpoint.owner_ref) {
            *proof
        } else {
            let token = crate::operation_history::StoredOwnerRecord::read_namespace(
                namespace,
                &checkpoint,
                pool,
                usage,
                limits,
            )?;
            let proof = OwnerProof {
                identity: token.identity(),
                position: token.position(),
                sizing: token.creation_sizing(),
                document: ProjectionRef::new(&checkpoint.document_ref)?,
            };
            drop(token);
            memo.remember_owner(checkpoint.owner_ref.clone(), proof, limits);
            proof
        };
        if proof.identity != checkpoint.identity
            || !proof.document.matches(&checkpoint.document_ref)
            || proof.position != checkpoint.position
            || proof.sizing.kind.role() != checkpoint.role
        {
            return Err(BundleError::Corrupt("checkpoint owner projection".into()));
        }
        // A cold open admits one reader at a time; it retains only the manual
        // token after every archived reader is dropped. This immutable proof
        // includes replay and every reachable state's derived fixed bounds.
        let _limits = proof.sizing.limits()?;
        Ok(checkpoint)
    };
    let _resident_checkpoints =
        inspect_checkpoints(index, checkpoints, inspect, Some(&root.manual_branch_id))?;
    let _receipts = root
        .receipt_index_ref
        .as_ref()
        .map(|r| {
            memo.read::<crate::receipts::ReceiptLedger>(
                namespace,
                r,
                usage,
                &mut fields,
                &manifest,
                limits,
            )
        })
        .transpose()?;
    let _issuers = root
        .issuer_state_ref
        .as_ref()
        .map(|r| {
            memo.read::<BTreeMap<crate::receipts::IssuerId, crate::receipts::IssuerState>>(
                namespace,
                r,
                usage,
                &mut fields,
                &manifest,
                limits,
            )
        })
        .transpose()?;
    #[cfg(any(test, feature = "test-util"))]
    crate::io_observer::note_publication_usage(
        &*usage
            .lock()
            .map_err(|_| BundleError::Capacity("usage poisoned"))?,
    );
    Ok(())
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::*;
    use crate::{
        bundle_copy::SessionStore,
        orchestration_accounting::AccountingRecord,
        orchestration_commit::RegisteredRunIndex,
        orchestration_records::{OrchestrationPayload, OrchestrationRecord},
    };

    #[test]
    #[allow(
        clippy::too_many_lines,
        reason = "real cold and warm reads under one profile, with and without baseline pressure"
    )]
    fn linear_run_warm_ownership_keeps_the_cold_base_overlap() {
        let temp = kinewright_media::test_support::TempDirectory::new_in(
            &kinewright_media::test_support::workspace_target_dir(),
            "c5-warm-overlap",
        );
        let limits = StorageLimits::default();
        let mut session = SessionStore::create(temp.root(), limits.clone()).unwrap();
        let mut accounting = AccountingRecord::new(
            crate::bundle_records::ProjectId::fresh().unwrap(),
            crate::bundle_records::SessionId::fresh().unwrap(),
            1,
        )
        .unwrap();
        for _ in 0..8 {
            accounting
                .add_task(crate::bundle_records::SessionId::fresh().unwrap(), None)
                .unwrap();
        }
        let mut next = accounting.successor().unwrap();
        next.observe_clock(2, 1, true).unwrap();
        let base = OrchestrationRecord::retained(
            OrchestrationPayload::Accounting(Box::new(accounting)),
            None,
            session.store(),
        )
        .unwrap();
        let base = session.store_mut().admit_record(&base).unwrap();
        let current = OrchestrationRecord::retained(
            OrchestrationPayload::Accounting(Box::new(next)),
            Some(base.reference.clone()),
            session.store(),
        )
        .unwrap();
        let current = session.store_mut().admit_record(&current).unwrap();
        let manifest = session.store().manifest().unwrap();
        session
            .store()
            .with_namespace(|namespace| {
                let mut fields = BTreeSet::new();
                let cold = |limits: &StorageLimits, usage: &Arc<Mutex<StorageUsage>>| {
                    let value = read_record::<RegisteredRunIndex>(
                        namespace,
                        &current.reference,
                        usage,
                        &mut BTreeSet::new(),
                        limits,
                    )?;
                    super::super::validate_run_record_ownership(
                        namespace,
                        &value,
                        |reference| reference == &base.reference,
                        usage,
                        limits,
                    )
                };
                let usage = Arc::new(Mutex::new(StorageUsage::default()));
                cold(&limits, &usage)?;
                let tight = StorageLimits {
                    metadata_bytes: usage.lock().unwrap().peak_decoded_bytes + 4096,
                    ..limits
                };
                // Warm facts are established under this exact limits profile.
                let mut memo = VerifiedIdentityMemo::default();
                let usage = Arc::new(Mutex::new(StorageUsage::default()));
                cold(&tight, &usage)?;
                for reference in [&base.reference, &current.reference] {
                    drop(memo.read::<RegisteredRunIndex>(
                        namespace,
                        reference,
                        &usage,
                        &mut fields,
                        &manifest,
                        &tight,
                    )?);
                }
                // Earlier records in a larger candidate retain metadata. Leave
                // one byte less than the overlapping ownership read needs.
                let pressure =
                    StorageReservation::reserve(&usage, &tight, 0, 4097,  false, u64::MAX)?;
                // Each individual record fits: it is the ownership overlap that refuses.
                drop(read_record::<RegisteredRunIndex>(
                    namespace,
                    &current.reference,
                    &usage,
                    &mut fields,
                    &tight,
                )?);
                let refusal = cold(&tight, &usage).unwrap_err();
                assert!(matches!(
                    refusal,
                    BundleError::Capacity("metadata and decoded bytes")
                ));
                drop(pressure);
                assert_eq!(usage.lock().unwrap().decoded_bytes, 0);
                let cost = &memo.records[&current.reference];
                let usage = Arc::new(Mutex::new(StorageUsage::default()));
                let pressure =
                    StorageReservation::reserve(&usage, &tight, 0, 4097,  false, u64::MAX)?;
                drop(model_record_read(
                    &base.reference,
                    memo.records[&base.reference].decoded,
                    &usage,
                    &tight,
                )?);
                let refusal = cost
                    .read_run(
                        &current.reference,
                        &usage,
                        &mut fields,
                        &manifest,
                        &tight,
                        Some((&base.reference, &memo.records[&base.reference])),
                    )
                    .unwrap_err();
                assert!(matches!(
                    refusal,
                    BundleError::Capacity("metadata and decoded bytes")
                ));
                drop(pressure);
                assert_eq!(usage.lock().unwrap().decoded_bytes, 0);
                eprintln!("C5_WARM_COLD metadata_limit={} baseline=4097 cold_and_warm=metadata_and_decoded_bytes outstanding=0", tight.metadata_bytes);
                Ok(())
            })
            .unwrap();
    }
}
