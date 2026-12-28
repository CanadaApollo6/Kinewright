//! A checkpoint can outlive its issuer and the last receipt for its choice.
//! Cache only the immutable command proof. Membership belongs to each new root.
use super::{VerifiedIdentityMemo, publication::model_record_read, read_record};
use crate::{
    bundle::{BundleError, StudioRoot},
    bundle_records::{BranchCheckpoint, ObjectRef, RecordKind},
    namespace::ProjectNamespace,
    receipts::{IssuerId, IssuerState, ReceiptLedger, ReceiptResult},
    storage_budget::{StorageLimits, StorageReservation, StorageUsage},
    store::StoreManifest,
    studio_records::MetadataResult,
    take_choice::{PAGE_BYTES, TakeEvidence, TakeMap},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, Mutex},
};

pub(super) struct Proof {
    pub map: TakeMap,
    pub generation: u64,
    checkpoint: ObjectRef,
    charges: [u64; 3],
}

pub(super) fn proof<'a>(
    namespace: &ProjectNamespace,
    reference: &ObjectRef,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
    memo: &'a mut VerifiedIdentityMemo,
) -> Result<&'a Proof, BundleError> {
    use std::collections::btree_map::Entry;
    let scratch = || StorageReservation::reserve(usage, limits, 0, PAGE_BYTES * 2, false, u64::MAX);
    // The graph walk has already bounded the set of retained object IDs.
    match memo.readings.entry(reference.clone()) {
        Entry::Occupied(entry) => {
            let proof = entry.into_mut();
            let [map, evidence, original] = proof.charges;
            // A warm publication must still fit the overlapping cold reads.
            let _map = model_record_read(reference, map, usage, limits)?;
            let _evidence = model_record_read(&proof.map.evidence, evidence, usage, limits)?;
            let _original = model_record_read(&proof.checkpoint, original, usage, limits)?;
            let _scratch = scratch()?;
            Ok(proof)
        }
        Entry::Vacant(entry) => {
            let mut fields = BTreeSet::new();
            let map = read_record::<TakeMap>(namespace, reference, usage, &mut fields, limits)?;
            let evidence =
                read_record::<TakeEvidence>(namespace, &map.evidence, usage, &mut fields, limits)?;
            let checkpoint = &evidence.choice.expected_checkpoint;
            let original =
                read_record::<BranchCheckpoint>(namespace, checkpoint, usage, &mut fields, limits)?;
            let _scratch = scratch()?;
            let generation = map.verify_choice(&evidence.choice, &original)?;
            Ok(entry.insert(Proof {
                map: (*map).clone(),
                generation,
                checkpoint: checkpoint.clone(),
                charges: [
                    map.decoded_charge(),
                    evidence.decoded_charge(),
                    original.decoded_charge(),
                ],
            }))
        }
    }
}

pub(super) fn validate_retained(
    namespace: &ProjectNamespace,
    root: &StudioRoot,
    manifest: &StoreManifest,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
    memo: &mut VerifiedIdentityMemo,
) -> Result<(), BundleError> {
    if !manifest.required_kinds.contains(&RecordKind::TakeMap) {
        return Ok(());
    }
    let mut fields = BTreeSet::new();
    let ledger = root
        .receipt_index_ref
        .as_ref()
        .map(|r| read_record::<ReceiptLedger>(namespace, r, usage, &mut fields, limits))
        .transpose()?;
    let issuers = root
        .issuer_state_ref
        .as_ref()
        .map(|r| {
            read_record::<BTreeMap<IssuerId, IssuerState>>(namespace, r, usage, &mut fields, limits)
        })
        .transpose()?;
    // Each live or retired receipt was checked against its exact map above.
    // Archived ledgers are evidence only and cannot supply a current receipt.
    let mut retained = BTreeSet::new();
    if let Some(ledger) = &ledger {
        for receipt in ledger.detailed.iter().chain(&ledger.retired) {
            if let ReceiptResult::Metadata {
                result: MetadataResult::Reading(reference),
            } = &receipt.result
            {
                retained.insert(reference);
            }
        }
    }
    for reference in &manifest.objects {
        if reference.record_kind != RecordKind::TakeMap {
            continue;
        }
        let proof = proof(namespace, reference, usage, limits, memo)?;
        let command = &proof.map.envelope;
        if command.project_id != root.project_id
            && !root.origin_project_ids.contains(&command.project_id)
        {
            return Err(BundleError::Corrupt("reading project".into()));
        }
        if issuers
            .as_ref()
            .is_some_and(|state| state.contains_key(&command.id.issuer))
            != retained.contains(reference)
        {
            return Err(BundleError::Corrupt("reading issuer and receipt".into()));
        }
    }
    Ok(())
}
