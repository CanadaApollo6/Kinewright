//! Read-only graph admission. Damaged roots/objects remain untouched for inspection.
use crate::{
    bundle::{BundleError, BundleWriteAdmission, LoadedBundle, SupportInventory},
    bundle_records::{BranchCheckpoint, BranchId, ObjectRef, RecordKind},
    namespace::{PortablePath, ProjectNamespace},
    owned_inputs::OwnedInputManifest,
    storage_budget::{StorageLimits, StorageReservation, StorageUsage},
    store::{BundleRecord, ProjectStore, StoreManifest},
};
use kinewright_core::Document;
use serde::de::DeserializeOwned;
use std::borrow::Borrow;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Read,
    path::Path,
    sync::{Arc, Mutex},
};

mod checkpoint;
mod publication;
pub(crate) use publication::{OwnerProof, ProjectionRef};
mod restore;
pub use checkpoint::{UndoHistoryUnavailable, VerifiedCheckpointRecovery};
pub(crate) use publication::VerifiedIdentityMemo;
pub use restore::{PreparedCheckpointRestore, RecoverySelection, verify_projection_payloads};

pub(crate) fn inventory_path() -> Result<PortablePath, BundleError> {
    PortablePath::new(Path::new("studio/recovery/inventory"))
}
/// Extend the selected graph with the durable B3 inventory's content closure.
/// Archived automatic inventories are excluded by the same walk used on ordinary recovery.
#[allow(
    clippy::too_many_lines,
    reason = "one bounded inventory graph adoption before any residual deletion"
)]
pub(crate) fn retain_inventory_graph(
    namespace: &ProjectNamespace,
    retained: &mut StoreManifest,
    verified: &mut BTreeSet<String>,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
) -> Result<(), BundleError> {
    retain_inventory_graph_with_memo(namespace, retained, verified, usage, limits, None)
}
#[allow(
    clippy::too_many_lines,
    reason = "one bounded inventory graph adoption before any residual deletion"
)]
fn retain_inventory_graph_with_memo(
    namespace: &ProjectNamespace,
    retained: &mut StoreManifest,
    verified: &mut BTreeSet<String>,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
    mut memo: Option<&mut VerifiedIdentityMemo>,
) -> Result<(), BundleError> {
    let Some(bytes) = namespace.read(&inventory_path()?, limits.control_bytes)? else {
        return Ok(());
    };
    let inventory: StorageReservation<crate::store::RecoveryInventory> = decode(
        &bytes,
        usage,
        RecordKind::RootCheckpoint,
        &mut BTreeSet::new(),
        limits,
    )?;
    inventory.validate()?;
    for reference in inventory.references() {
        if verified.contains(&reference.sha256) {
            continue;
        }
        let (bytes, _charge) = read_bytes(namespace, &reference, usage, limits)?;
        let admission =
            BundleWriteAdmission::from_bytes_with_limits(None, bytes, Arc::clone(usage), limits)?;
        admission.require_supported()?;
        let Some(root) = admission.data.file.as_ref().and_then(|f| f.studio.as_ref()) else {
            // A pre-migration backup has no child graph.
            retained
                .dependencies
                .insert(reference.sha256.clone(), vec![]);
            retained.objects.push(reference.clone());
            verified.insert(reference.sha256);
            continue;
        };
        let manifest = read_record::<StoreManifest>(
            namespace,
            &root.store_manifest_ref,
            usage,
            &mut BTreeSet::new(),
            limits,
        )?;
        let mut objects: BTreeMap<_, _> = manifest
            .objects
            .iter()
            .map(|r| (r.sha256.clone(), r.clone()))
            .collect();
        objects.insert(
            root.store_manifest_ref.sha256.clone(),
            root.store_manifest_ref.clone(),
        );
        let mut found = BTreeSet::new();
        for child in root.references() {
            walk(
                &child,
                &objects,
                &manifest,
                &mut BTreeSet::new(),
                &mut BTreeSet::new(),
                &mut found,
                false,
                0,
                limits,
            )?;
        }
        if retained
            .objects
            .len()
            .checked_add(found.iter().filter(|h| !verified.contains(*h)).count() + 1)
            .is_none_or(|n| n as u64 > limits.objects)
        {
            return Err(BundleError::Capacity("recovery inventory object overlap"));
        }
        for hash in found {
            let object = &objects[&hash];
            if verified.contains(&hash) {
                continue;
            }
            if let Some(memo) = memo.as_deref_mut() {
                memo.verify_identity(namespace, object, usage, limits)?;
            } else {
                ProjectStore::verify_in_namespace(namespace, object, usage, limits)?;
            }
            let dependencies = if *object == root.store_manifest_ref {
                manifest.durable_pins.clone()
            } else {
                manifest
                    .dependencies
                    .get(&hash)
                    .cloned()
                    .ok_or_else(|| BundleError::Corrupt("inventory content edge row".into()))?
            };
            retained.dependencies.insert(hash.clone(), dependencies);
            let inventory_edges = if *object == root.store_manifest_ref {
                manifest.recovery.references()
            } else {
                manifest
                    .inventory_dependencies
                    .get(&hash)
                    .cloned()
                    .unwrap_or_default()
            };
            if !inventory_edges.is_empty() {
                retained
                    .inventory_dependencies
                    .insert(hash.clone(), inventory_edges);
            }
            retained.objects.push(object.clone());
            verified.insert(hash);
        }
        retained
            .dependencies
            .insert(reference.sha256.clone(), root.references());
        retained.objects.push(reference.clone());
        verified.insert(reference.sha256);
    }
    Ok(())
}
pub(crate) fn base_apis() -> BTreeMap<String, u32> {
    [("bundle", 1), ("core-history", 1), ("owned-inputs", 1)]
        .into_iter()
        .map(|(k, v)| (k.into(), v))
        .collect()
}
pub(crate) fn supported_apis() -> BTreeMap<String, u32> {
    let mut apis = base_apis();
    apis.insert("studio".into(), 1);
    apis.insert("take-choice".into(), 1);
    apis.insert("orchestration".into(), 1);
    apis.insert("manual-switch".into(), 1);
    apis.insert("host-switch".into(), 1);
    apis.insert("rescue-copy".into(), 1);
    #[cfg(any(test, feature = "test-util"))]
    MASKED_API.with(|mask| {
        if let Some(key) = mask.borrow().as_ref() {
            apis.remove(key);
        }
    });
    apis
}
pub(crate) fn validate_manifest_apis(
    manifest: &StoreManifest,
    generation: u64,
) -> Result<(), BundleError> {
    for (hash, role) in &manifest.evidence_roles {
        if role != crate::rescue_record::RESCUE_ROLE
            || !manifest
                .objects
                .iter()
                .any(|r| r.sha256 == *hash && r.record_kind == RecordKind::OwnedEvidence)
        {
            return Err(BundleError::Unsupported("evidence attachment role".into()));
        }
    }
    let mut required =
        crate::rescue_record::required_apis(generation, !manifest.evidence_roles.is_empty());
    crate::studio_store::add_required_apis(
        &mut required,
        manifest.objects.iter().map(|r| r.record_kind),
    );
    crate::rescue_record::check_apis(&manifest.required_apis, &required)
}
pub(crate) fn validate_evidence(
    namespace: &ProjectNamespace,
    reference: &ObjectRef,
    usage: &Arc<Mutex<StorageUsage>>,
    manifest: &StoreManifest,
    limits: &StorageLimits,
) -> Result<(), BundleError> {
    #[derive(serde::Deserialize)]
    struct RoleProbe {
        #[serde(default, deserialize_with = "role_present")]
        role: bool,
    }
    fn role_present<'de, D: serde::Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        <serde::de::IgnoredAny as serde::Deserialize>::deserialize(d).map(|_| true)
    }

    if reference.byte_length > crate::rescue_record::PROVENANCE_BYTES as u64 {
        if manifest.evidence_roles.contains_key(&reference.sha256) {
            return Err(BundleError::Capacity("rescue provenance"));
        }
        // A missing attachment declaration cannot hide an oversized raw rescue role.
        // Deserialize only key presence, skipping large payloads without a Value tree.
        let (bytes, _charge) = read_bytes(namespace, reference, usage, limits)?;
        if serde_json::from_slice::<RoleProbe>(&bytes).is_ok_and(|probe| probe.role) {
            return Err(BundleError::Capacity("rescue provenance"));
        }
        return Ok(());
    }
    let (bytes, _charge) = read_bytes(namespace, reference, usage, limits)?;
    let record = crate::rescue_record::parse(&bytes)?;
    crate::rescue_record::validate_attachment(reference, record.as_ref(), manifest)?;
    if record.is_some() && manifest.required_apis.get("rescue-copy") != Some(&1) {
        return Err(BundleError::Unsupported("rescue-copy declaration".into()));
    }
    Ok(())
}
pub(crate) fn decode<T: DeserializeOwned>(
    bytes: &[u8],
    usage: &Arc<Mutex<StorageUsage>>,
    kind: RecordKind,
    fields: &mut BTreeSet<String>,
    limits: &StorageLimits,
) -> Result<StorageReservation<T>, BundleError> {
    decode_for_read(bytes, usage, kind, fields, limits, false)
}
fn decode_for_read<T: DeserializeOwned>(
    bytes: &[u8],
    usage: &Arc<Mutex<StorageUsage>>,
    kind: RecordKind,
    fields: &mut BTreeSet<String>,
    limits: &StorageLimits,
    retained: bool,
) -> Result<StorageReservation<T>, BundleError> {
    let scratch = StorageReservation::reserve_for_retained_read(
        usage,
        limits,
        0,
        limits.decoded_record_bytes,
        false,
        u64::MAX,
        retained,
    )?;
    if kind == RecordKind::OperationHistory {
        let charge = crate::operation_history::stored::compact_decode_charge(bytes)?;
        drop(scratch);
        let (value, _shadow) = decoded_reservations_for_read(charge, usage, limits, retained)?;
        let record =
            serde_json::from_slice(bytes).map_err(|e| BundleError::Corrupt(e.to_string()))?;
        return Ok(value.hold(record));
    }
    let wire_charge = if kind == RecordKind::Document {
        crate::store::preflight_document_value(bytes, limits)?
    } else {
        crate::store::preflight_record(bytes, limits)?
    };
    let charge = wire_charge;
    drop(scratch);
    let (value, shadow) = decoded_reservations_for_read(charge, usage, limits, retained)?;
    let _parser = if kind == RecordKind::Document {
        Some(StorageReservation::reserve_for_retained_read(
            usage,
            limits,
            0,
            2 * bytes.len() as u64,
            false,
            u64::MAX,
            retained,
        )?)
    } else {
        None
    };
    let raw: serde_json::Value =
        serde_json::from_slice(bytes).map_err(|e| BundleError::Corrupt(e.to_string()))?;
    support_semantics(&raw)?;
    let observed = match kind {
        RecordKind::Document => kinewright_core::document_support_fields(&raw),
        _ => Ok(BTreeSet::new()),
    }
    .map_err(BundleError::Unsupported)?;
    fields.extend(observed);
    // Raw support runs first; typed closed records then enforce shape and required fields.
    let typed = serde_json::from_value(raw).map_err(|e| BundleError::Corrupt(e.to_string()))?;
    drop(shadow);
    Ok(value.hold(typed))
}
fn validate_receipt_bindings(
    namespace: &ProjectNamespace,
    ledger: &crate::receipts::ReceiptLedger,
    manifest: &StoreManifest,
    usage: &Arc<Mutex<StorageUsage>>,
    fields: &mut BTreeSet<String>,
    limits: &StorageLimits,
) -> Result<(), BundleError> {
    if ledger.has_switch() && manifest.required_apis.get("host-switch") != Some(&1) {
        return Err(BundleError::Unsupported("host-switch declaration".into()));
    }
    for receipt in ledger.detailed.iter().chain(&ledger.retired) {
        if let crate::receipts::ReceiptResult::Metadata {
            result: crate::studio_records::MetadataResult::Reading(reference),
        } = &receipt.result
        {
            let map = read_record::<crate::take_choice::TakeMap>(
                namespace, reference, usage, fields, limits,
            )?;
            let evidence = read_record::<crate::take_choice::TakeEvidence>(
                namespace,
                &map.evidence,
                usage,
                fields,
                limits,
            )?;
            let original = read_record::<BranchCheckpoint>(
                namespace,
                &evidence.choice.expected_checkpoint,
                usage,
                fields,
                limits,
            )?;
            let _scratch = StorageReservation::reserve(
                usage,
                limits,
                0,
                crate::take_choice::PAGE_BYTES * 2,
                false,
                u64::MAX,
            )?;
            map.verify_receipt(receipt, &evidence.choice, &original)?;
        }
        if let crate::receipts::ReceiptResult::Switch { result } = &receipt.result {
            for branch in [&result.old, &result.new] {
                let checkpoint = read_record::<BranchCheckpoint>(
                    namespace,
                    &branch.checkpoint,
                    usage,
                    fields,
                    limits,
                )?;
                if crate::bundle_switch::SwitchBranch::from_checkpoint(
                    branch.checkpoint.clone(),
                    &checkpoint,
                ) != *branch
                {
                    return Err(BundleError::Corrupt(
                        "switch receipt checkpoint agreement".into(),
                    ));
                }
            }
        }
    }
    Ok(())
}
fn check_encoded_record(reference: &ObjectRef, limits: &StorageLimits) -> Result<(), BundleError> {
    let cap = match reference.record_kind {
        RecordKind::RootCheckpoint => limits.control_bytes,
        _ => limits.decoded_record_bytes,
    };
    if reference.byte_length > cap {
        return Err(BundleError::Capacity("encoded metadata record"));
    }
    Ok(())
}
fn decoded_reservations_for_read(
    charge: u64,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
    retained: bool,
) -> Result<(StorageReservation, StorageReservation), BundleError> {
    let shadow = StorageReservation::reserve_for_retained_read(
        usage,
        limits,
        0,
        charge,
        false,
        u64::MAX,
        retained,
    )?;
    let value = StorageReservation::reserve_for_retained_read(
        usage,
        limits,
        0,
        charge,
        false,
        u64::MAX,
        retained,
    )?;
    Ok((value, shadow))
}
fn decoded_reservations(
    charge: u64,
    _kind: RecordKind,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
) -> Result<(StorageReservation, StorageReservation), BundleError> {
    decoded_reservations_for_read(charge, usage, limits, false)
}
pub(crate) fn read_bytes(
    namespace: &ProjectNamespace,
    reference: &ObjectRef,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
) -> Result<(Vec<u8>, StorageReservation), BundleError> {
    read_bytes_for_read(namespace, reference, usage, limits, false)
}
fn read_bytes_for_read(
    namespace: &ProjectNamespace,
    reference: &ObjectRef,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
    retained: bool,
) -> Result<(Vec<u8>, StorageReservation), BundleError> {
    check_encoded_record(reference, limits)?;
    let charge = StorageReservation::reserve_for_retained_read(
        usage,
        limits,
        0,
        reference.byte_length,
        false,
        u64::MAX,
        retained,
    )?;
    let mut file =
        ProjectStore::verify_in_namespace_for_read(namespace, reference, usage, limits, retained)?;
    let bytes = bounded_bytes(&mut file, reference.byte_length)?;
    if bytes.len() as u64 != reference.byte_length {
        return Err(BundleError::Corrupt("record changed while decoding".into()));
    }
    Ok((bytes, charge))
}
pub(crate) fn read_record<T: BundleRecord>(
    namespace: &ProjectNamespace,
    reference: &ObjectRef,
    usage: &Arc<Mutex<StorageUsage>>,
    fields: &mut BTreeSet<String>,
    limits: &StorageLimits,
) -> Result<StorageReservation<T>, BundleError> {
    if reference.record_kind != T::KIND {
        return Err(BundleError::Corrupt("record reference kind".into()));
    }
    let (bytes, _encoded) = read_bytes(namespace, reference, usage, limits)?;
    let record: StorageReservation<T> =
        decode(&bytes, usage, reference.record_kind, fields, limits)?;
    record.validate(limits)?;
    Ok(record)
}
/// Read an already retained immutable cut while a later root publication is
/// uncertain. Every byte and typed value retains its normal bound and charge.
pub(crate) fn read_retained_record<T: BundleRecord>(
    namespace: &ProjectNamespace,
    reference: &ObjectRef,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
) -> Result<StorageReservation<T>, BundleError> {
    if reference.record_kind != T::KIND {
        return Err(BundleError::Corrupt("record reference kind".into()));
    }
    let (bytes, _encoded) = read_bytes_for_read(namespace, reference, usage, limits, true)?;
    let record: StorageReservation<T> = decode_for_read(
        &bytes,
        usage,
        reference.record_kind,
        &mut BTreeSet::new(),
        limits,
        true,
    )?;
    record.validate(limits)?;
    Ok(record)
}
/// Shared by cold open and publication fit. Never follows a chain of bases.
fn validate_run_record_ownership(
    namespace: &ProjectNamespace,
    value: &crate::orchestration_commit::RegisteredRunIndex,
    contains: impl FnOnce(&ObjectRef) -> bool,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
) -> Result<(), BundleError> {
    if let crate::orchestration_commit::RegisteredRunIndex::Record(record) = value {
        record.validate_stored_retention_kind()?;
    }
    if let crate::orchestration_commit::RegisteredRunIndex::Record(record) = value
        && let crate::orchestration_retention::Retention::Introduced { base, .. } =
            &record.retention
    {
        let before = if let Some(base) = base {
            if !contains(base) {
                return Err(BundleError::Corrupt("unretained run ownership base".into()));
            }
            Some(read_record::<
                crate::orchestration_records::OrchestrationRecord,
            >(
                namespace, base, usage, &mut BTreeSet::new(), limits
            )?)
        } else {
            None
        };
        record.validate_introductions(base.as_ref(), before.as_deref())?;
    }
    Ok(())
}
fn compare_edges<T: BundleRecord>(
    reference: &ObjectRef,
    record: &T,
    manifest: &StoreManifest,
) -> Result<(), BundleError> {
    compare_declared_edges(
        reference,
        &record.dependencies(),
        &record.inventory_dependencies(),
        manifest,
    )
}
fn compare_declared_edges(
    reference: &ObjectRef,
    dependencies: &[ObjectRef],
    inventory_dependencies: &[ObjectRef],
    manifest: &StoreManifest,
) -> Result<(), BundleError> {
    let mut expected = dependencies.to_vec();
    expected.sort();
    expected.dedup();
    let mut actual = manifest
        .dependencies
        .get(&reference.sha256)
        .cloned()
        .ok_or_else(|| BundleError::Corrupt("omitted edge declaration".into()))?;
    actual.sort();
    actual.dedup();
    if actual != expected {
        return Err(BundleError::Corrupt(
            "raw record/dependency inventory mismatch".into(),
        ));
    }
    let mut inventory = inventory_dependencies.to_vec();
    inventory.sort();
    inventory.dedup();
    let mut declared = manifest
        .inventory_dependencies
        .get(&reference.sha256)
        .cloned()
        .unwrap_or_default();
    declared.sort();
    declared.dedup();
    if inventory != declared {
        return Err(BundleError::Corrupt(
            "recovery edge inventory mismatch".into(),
        ));
    }
    Ok(())
}
#[allow(
    clippy::too_many_arguments,
    reason = "bounded graph traversal retains independent cycle and reachability sets"
)]
fn walk<K: Borrow<str> + Ord, V: Borrow<ObjectRef>>(
    reference: &ObjectRef,
    objects: &BTreeMap<K, V>,
    manifest: &StoreManifest,
    visited: &mut BTreeSet<(String, bool)>,
    active: &mut BTreeSet<String>,
    found: &mut BTreeSet<String>,
    inventory: bool,
    depth: u64,
    limits: &StorageLimits,
) -> Result<(), BundleError> {
    if depth > limits.graph_depth {
        return Err(BundleError::Capacity("graph depth"));
    }
    if objects.get(reference.sha256.as_str()).map(Borrow::borrow) != Some(reference) {
        return Err(BundleError::Corrupt(
            "missing/conflicting object declaration".into(),
        ));
    }
    let inventory = inventory && reference.record_kind != RecordKind::RootCheckpoint;
    if active.contains(&reference.sha256) {
        return Err(BundleError::Corrupt("graph cycle".into()));
    }
    if !visited.insert((reference.sha256.clone(), inventory)) {
        return Ok(());
    }
    active.insert(reference.sha256.clone());
    let edges = if reference.record_kind == RecordKind::StoreManifest
        && !manifest.dependencies.contains_key(&reference.sha256)
    {
        manifest.durable_pins.clone()
    } else {
        manifest
            .dependencies
            .get(&reference.sha256)
            .cloned()
            .ok_or_else(|| BundleError::Corrupt("missing edge row".into()))?
    };
    for edge in edges {
        walk(
            &edge,
            objects,
            manifest,
            visited,
            active,
            found,
            inventory,
            depth + 1,
            limits,
        )?;
    }
    if inventory {
        let edges = if reference.record_kind == RecordKind::StoreManifest
            && !manifest.dependencies.contains_key(&reference.sha256)
        {
            manifest.recovery.references()
        } else {
            manifest
                .inventory_dependencies
                .get(&reference.sha256)
                .cloned()
                .unwrap_or_default()
        };
        for edge in edges {
            walk(
                &edge,
                objects,
                manifest,
                visited,
                active,
                found,
                true,
                depth + 1,
                limits,
            )?;
        }
    }
    active.remove(&reference.sha256);
    found.insert(reference.sha256.clone());
    Ok(())
}
fn account_graph_storage(
    namespace: &ProjectNamespace,
    admission: &BundleWriteAdmission,
    manifest: &StoreManifest,
    limits: &StorageLimits,
    memo: Option<&mut VerifiedIdentityMemo>,
) -> Result<(), BundleError> {
    let root = admission
        .data
        .file
        .as_ref()
        .and_then(|f| f.studio.as_ref())
        .ok_or_else(|| BundleError::Corrupt("missing Studio root".into()))?;
    let usage = &admission.data.usage;
    // Include the real recovery inventory's independently retained closure, as writer open does.
    let mut accounted = manifest.clone();
    let mut accounted_hashes: BTreeSet<_> =
        accounted.objects.iter().map(|r| r.sha256.clone()).collect();
    accounted_hashes.insert(root.store_manifest_ref.sha256.clone());
    retain_inventory_graph_with_memo(
        namespace,
        &mut accounted,
        &mut accounted_hashes,
        usage,
        limits,
        memo,
    )?;
    crate::take_choice::validate_inventory(&accounted.objects)?;
    let inventory_bytes = namespace
        .read(&inventory_path()?, limits.control_bytes)?
        .map_or(0, |b| b.len() as u64);
    let mut metadata = (admission.raw_bytes().len() as u64)
        .checked_add(inventory_bytes)
        .and_then(|n| {
            n.checked_add(
                crate::storage_budget::object_metadata_charge(
                    &root.store_manifest_ref,
                    manifest.durable_pins.len(),
                )
                .ok()?,
            )
        })
        .ok_or(BundleError::Capacity("control metadata overflow"))?;
    let mut owned = 0_u64;
    for reference in &accounted.objects {
        metadata = metadata
            .checked_add(crate::storage_budget::object_metadata_charge(
                reference,
                accounted
                    .dependencies
                    .get(&reference.sha256)
                    .map_or(0, Vec::len),
            )?)
            .ok_or(BundleError::Capacity("graph metadata overflow"))?;
        if reference.record_kind.is_owned_bytes() {
            owned = owned
                .checked_add(reference.byte_length)
                .ok_or(BundleError::Capacity("graph bytes overflow"))?;
        }
    }
    if owned > limits.owned_bytes
        || metadata > limits.metadata_bytes
        || accounted.objects.len() as u64 >= limits.objects
    {
        return Err(BundleError::Capacity("graph quota"));
    }
    {
        let mut state = usage
            .lock()
            .map_err(|_| BundleError::Capacity("usage poisoned"))?;
        if metadata
            .checked_add(state.decoded_bytes)
            .and_then(|bytes| bytes.checked_sub(state.decoder_bytes))
            .is_none_or(|n| n > limits.metadata_bytes)
            || state.decoder_bytes > limits.decoder_bytes
        {
            return Err(BundleError::Capacity("graph and decoded overlap"));
        }
        state.metadata_bytes = metadata;
        state.owned_bytes = owned;
    }
    Ok(())
}
fn validate_archived_root(
    namespace: &ProjectNamespace,
    reference: &ObjectRef,
    usage: &Arc<Mutex<StorageUsage>>,
    fields: &mut BTreeSet<String>,
    manifest: &StoreManifest,
    limits: &StorageLimits,
) -> Result<(), BundleError> {
    let (bytes, _charge) = read_bytes(namespace, reference, usage, limits)?;
    let prior =
        BundleWriteAdmission::from_bytes_with_limits(None, bytes, Arc::clone(usage), limits)?;
    prior.require_supported()?;
    fields.extend(prior.data.inventory.required_fields.iter().cloned());
    if let Some(root) = prior.data.file.as_ref().and_then(|f| f.studio.as_ref()) {
        crate::rescue_record::check_apis(
            &manifest.required_apis,
            &crate::rescue_record::required_apis(root.manual_switch_generation, false),
        )?;
    }
    let expected = prior
        .data
        .file
        .as_ref()
        .and_then(|f| f.studio.as_ref())
        .map_or_else(Vec::new, super::bundle::StudioRoot::references);
    let actual = manifest
        .dependencies
        .get(&reference.sha256)
        .ok_or_else(|| BundleError::Corrupt("root checkpoint edges".into()))?;
    let mut expected = expected;
    expected.sort();
    expected.dedup();
    let mut actual = actual.clone();
    actual.sort();
    actual.dedup();
    if expected != actual {
        return Err(BundleError::Corrupt("root checkpoint content edges".into()));
    }
    Ok(())
}
/// Membership and ordering come exclusively from the candidate index. Archived checkpoints follow
/// current ones, keeping their temporary decode/replay overlap in the same admission schedule.
fn inspect_checkpoints<T>(
    index: &BTreeMap<BranchId, ObjectRef>,
    mut checkpoints: BTreeMap<String, StorageReservation<BranchCheckpoint>>,
    mut inspect: impl FnMut(
        &BranchId,
        StorageReservation<BranchCheckpoint>,
        bool,
    ) -> Result<T, BundleError>,
    last: Option<&BranchId>,
) -> Result<BTreeMap<BranchId, T>, BundleError> {
    let mut branches = BTreeMap::new();
    let delayed = last
        .and_then(|id| index.get(id).map(|reference| (id, reference)))
        .map(|(id, reference)| {
            checkpoints
                .remove(&reference.sha256)
                .map(|checkpoint| (id, checkpoint))
                .ok_or_else(|| BundleError::Corrupt("missing manual checkpoint".into()))
        })
        .transpose()?;
    for (id, reference) in index.iter().filter(|(id, _)| Some(*id) != last) {
        let checkpoint = checkpoints
            .remove(&reference.sha256)
            .ok_or_else(|| BundleError::Corrupt("missing branch checkpoint".into()))?;
        if checkpoint.branch_id != *id {
            return Err(BundleError::Corrupt("current branch binding".into()));
        }
        branches.insert(id.clone(), inspect(id, checkpoint, true)?);
    }
    for checkpoint in checkpoints.into_values() {
        let id = checkpoint.branch_id.clone();
        drop(inspect(&id, checkpoint, false)?);
    }
    if let Some((id, checkpoint)) = delayed {
        if checkpoint.branch_id != *id {
            return Err(BundleError::Corrupt("manual branch binding".into()));
        }
        branches.insert(id.clone(), inspect(id, checkpoint, true)?);
    }
    Ok(branches)
}
pub(crate) fn read(
    path: &Path,
    pool: &crate::operation_history::HistoryPool,
) -> Result<LoadedBundle, BundleError> {
    read_with_limits(path, StorageLimits::default(), pool)
}
pub(crate) fn read_with_limits(
    path: &Path,
    limits: StorageLimits,
    pool: &crate::operation_history::HistoryPool,
) -> Result<LoadedBundle, BundleError> {
    limits.validate()?;
    let namespace = ProjectNamespace::inspect(path)?;
    let bytes = namespace
        .read_root()?
        .ok_or_else(|| BundleError::Corrupt("missing root".into()))?;
    read_graph(namespace, bytes, limits, pool)
}
/// The publisher runs the identical empty-reader schedule under its pinned namespace.
/// These operation-local reservations are never installed in the writer's physical ledger.
pub(crate) fn validate_publication_reopen_fit(
    namespace: &ProjectNamespace,
    bytes: &[u8],
    limits: &StorageLimits,
    memo: &mut VerifiedIdentityMemo,
    pool: &crate::operation_history::HistoryPool,
) -> Result<(), BundleError> {
    #[cfg(any(test, feature = "test-util"))]
    let started = std::time::Instant::now();
    let result = publication::validate(namespace, bytes, limits, memo, pool);
    #[cfg(any(test, feature = "test-util"))]
    crate::io_observer::note_publication_fit(started.elapsed());
    result
}
#[allow(
    clippy::too_many_lines,
    reason = "one shared reader/publisher admission and traversal schedule"
)]
pub(crate) fn read_graph<N: Borrow<ProjectNamespace>>(
    namespace_owner: N,
    bytes: Vec<u8>,
    profile: StorageLimits,
    pool: &crate::operation_history::HistoryPool,
) -> Result<LoadedBundle<N>, BundleError> {
    profile.validate()?;
    let namespace = namespace_owner.borrow();
    let limits = &profile;
    let admission = BundleWriteAdmission::from_bytes_with_limits(
        Some(namespace.identity().resolved_root.clone()),
        bytes,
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
    let manifest: StorageReservation<StoreManifest> = read_record(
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
        return Err(BundleError::Corrupt(
            "root/store identity or generation mismatch".into(),
        ));
    }
    validate_manifest_apis(&manifest, root.manual_switch_generation)?;
    account_graph_storage(namespace, &admission, &manifest, limits, None)?;
    let mut objects = BTreeMap::new();
    for reference in &manifest.objects {
        reference.validate()?;
        if objects
            .insert(reference.sha256.clone(), reference.clone())
            .is_some()
        {
            return Err(BundleError::Corrupt("duplicate object declaration".into()));
        }
    }
    if objects.len() as u64 >= limits.objects
        || objects
            .insert(
                root.store_manifest_ref.sha256.clone(),
                root.store_manifest_ref.clone(),
            )
            .is_some()
    {
        return Err(BundleError::Corrupt(
            "manifest self reference/object cap".into(),
        ));
    }
    if manifest.dependencies.len() != manifest.objects.len()
        || manifest
            .inventory_dependencies
            .keys()
            .any(|h| !objects.contains_key(h))
    {
        return Err(BundleError::Corrupt(
            "extraneous/missing inventory row".into(),
        ));
    }
    let kinds: BTreeSet<_> = objects.values().map(|r| r.record_kind).collect();
    if manifest.required_kinds != kinds {
        return Err(BundleError::Unsupported(
            "required kind inventory differs from retained graph".into(),
        ));
    }
    let mut found = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut active = BTreeSet::new();
    for reference in &root.references() {
        walk(
            reference,
            &objects,
            &manifest,
            &mut visited,
            &mut active,
            &mut found,
            true,
            0,
            limits,
        )?;
    }
    if found.len() != objects.len() {
        return Err(BundleError::Corrupt(
            "unreachable manifest object declaration".into(),
        ));
    }
    let mut verified = BTreeSet::from([root.store_manifest_ref.sha256.clone()]);
    let mut checkpoints = BTreeMap::new();

    let mut memo = VerifiedIdentityMemo::default();
    let mut indexes = BTreeMap::new();
    let mut input_manifests = BTreeSet::new();
    let mut chunk_tables = BTreeMap::new();
    for reference in &manifest.objects {
        macro_rules! admit {
            ($ty:ty) => {{
                let mut observed = BTreeSet::new();
                let value = read_record::<$ty>(namespace, reference, usage, &mut observed, limits)?;
                compare_edges(reference, &*value, &manifest)?;
                memo.remember(
                    reference,
                    &*value,
                    value.decoded_charge(),
                    Some(observed.clone()),
                    limits,
                );
                fields.extend(observed);
                value
            }};
        }
        match reference.record_kind {
            RecordKind::TakeMap => {
                admit!(crate::take_choice::TakeMap);
            }
            RecordKind::TakeEvidence => {
                admit!(crate::take_choice::TakeEvidence);
            }
            RecordKind::VersionIndex => {
                admit!(crate::studio_records::VersionIndex);
            }
            RecordKind::EditorialAudit => {
                admit!(crate::editorial::EditorialAudit);
            }
            RecordKind::EditorialRationale => {
                admit!(crate::editorial::EditorialRationale);
            }
            RecordKind::RulebookRevision => {
                admit!(crate::editorial::RulebookRevision);
            }
            RecordKind::RulebookProposal => {
                admit!(crate::editorial::RulebookProposal);
            }
            RecordKind::ReviewAnnotations => {
                admit!(crate::review_job::StoredReviewAnnotations);
            }
            RecordKind::ReviewExpectations => {
                admit!(crate::review_job::StoredReviewExpectations);
            }
            RecordKind::ReviewRequest => {
                admit!(crate::review_job::ReviewRequest);
            }
            RecordKind::ReviewJob => {
                admit!(crate::review_job::ReviewJob);
            }
            RecordKind::ReviewArtifact => {
                admit!(crate::review_job::ReviewArtifact);
            }
            RecordKind::ReviewEvidence => {
                admit!(crate::review_job::ReviewEvidence);
            }
            RecordKind::ReviewReceipt => {
                admit!(crate::review_job::ReviewReceipt);
            }
            RecordKind::FeedbackIndex => {
                admit!(crate::studio_records::FeedbackIndex);
            }
            RecordKind::FeedbackRevision => {
                admit!(crate::studio_records::FeedbackRevision);
            }
            RecordKind::FeedbackBatch => {
                admit!(crate::studio_records::FeedbackBatch);
            }
            RecordKind::RunIndex => {
                let value = admit!(crate::orchestration_commit::RegisteredRunIndex);
                validate_run_record_ownership(
                    namespace,
                    &value,
                    |base| objects.get(&base.sha256) == Some(base),
                    usage,
                    limits,
                )?;
            }
            RecordKind::RunSnapshot => {
                admit!(crate::studio_records::RunSnapshotRecord);
            }
            RecordKind::RunEventSegment => {
                admit!(crate::studio_records::RunEventSegment);
            }
            RecordKind::RunEffect => {
                admit!(crate::studio_records::RunEffectRecord);
            }
            RecordKind::RunRequest => {
                admit!(crate::studio_records::RunRequestRecord);
            }
            RecordKind::RunDelivery => {
                admit!(crate::studio_records::RunDeliveryRecord);
            }
            RecordKind::RunResult => {
                admit!(crate::studio_records::RunResultRecord);
            }
            RecordKind::RunUsage => {
                admit!(crate::studio_records::RunUsageRecord);
            }
            RecordKind::Document => {
                let _value = admit!(Document);
            }
            RecordKind::OperationHistory => {
                let _value = admit!(crate::operation_history::StoredOwnerRecord);
            }
            RecordKind::BranchCheckpoint => {
                checkpoints.insert(reference.sha256.clone(), admit!(BranchCheckpoint));
            }
            RecordKind::BranchIndex => {
                indexes.insert(
                    reference.sha256.clone(),
                    admit!(BTreeMap<BranchId, ObjectRef>),
                );
            }
            RecordKind::SpecialistBase => {
                let _value = admit!(crate::bundle_records::SpecialistBaseRecord);
            }
            RecordKind::InputManifest => {
                let _manifest = admit!(OwnedInputManifest);
                input_manifests.insert(reference.sha256.clone());
            }
            RecordKind::InputChunkTable => {
                let value = admit!(crate::owned_inputs::InputChunkTable);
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
                chunk_tables.insert(reference.sha256.clone(), value);
            }
            RecordKind::ReceiptIndex => {
                let value = admit!(crate::receipts::ReceiptLedger);
                validate_receipt_bindings(
                    namespace,
                    &value,
                    &manifest,
                    usage,
                    &mut fields,
                    limits,
                )?;
            }
            RecordKind::IssuerState => {
                let _value =
                    admit!(BTreeMap<crate::receipts::IssuerId,crate::receipts::IssuerState>);
            }

            RecordKind::StoreManifest => {
                let value = admit!(StoreManifest);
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
        verified.insert(reference.sha256.clone());
    }
    for reference in objects
        .values()
        .filter(|r| r.record_kind == RecordKind::InputManifest)
    {
        let inputs =
            read_record::<OwnedInputManifest>(namespace, reference, usage, &mut fields, limits)?;
        for entry in &inputs.entries {
            if entry.object.record_kind == RecordKind::OwnedMedia {
                let reference = entry.chunk_table_ref()?;
                chunk_tables
                    .get(&reference.sha256)
                    .ok_or_else(|| BundleError::Corrupt("missing admitted chunk table".into()))?
                    .validate_binding(&entry.object, limits)?;
            }
        }
    }
    validate_studio_records(namespace, root, usage, limits)?;
    if fields != manifest.required_fields {
        return Err(BundleError::Unsupported(
            "raw field inventory differs from declaration".into(),
        ));
    }
    let index = indexes
        .get(&root.branch_index_ref.sha256)
        .ok_or_else(|| BundleError::Corrupt("missing branch index".into()))?;
    // Validate one owner at a time. Retain the manual token last, so two
    // live project tabs and this read never require a fourth Ordinary lease.
    let inspect_checkpoint = |id: &BranchId,
                              checkpoint: StorageReservation<BranchCheckpoint>,
                              active: bool|
     -> Result<crate::bundle::LoadedBranch, BundleError> {
        let scope = checkpoint
            .stream
            .as_ref()
            .map(|stream| &stream.seed().project);
        let inherited = scope.is_some_and(|project| root.origin_project_ids.contains(project));
        // A plain copy retains task checkpoints verbatim, but removes their run
        // authority. Only a person can select these branches, which starts a new
        // destination epoch. Manual and registered agent checkpoints must still
        // carry this project's stream scope.
        let plain_inherited =
            id != &root.manual_branch_id && !root.candidate_recovery.contains_key(id) && inherited;
        if (active && !plain_inherited) || !inherited {
            checkpoint.validate_scope(&root.project_id)?;
        }
        let input = read_record::<OwnedInputManifest>(
            namespace,
            &checkpoint.input_manifest_ref,
            usage,
            &mut BTreeSet::new(),
            limits,
        )?;
        let valid_owner = |input: &OwnedInputManifest| match (&input.project_id, &input.session_id)
        {
            (Some(project), None) => {
                project == &root.project_id || root.origin_project_ids.contains(project)
            }
            (None, Some(session)) => root.origin_session_ids.contains(session),
            _ => false,
        };
        if !valid_owner(&input) {
            return Err(BundleError::Identity("branch input owner".into()));
        }
        let dependencies = manifest
            .dependencies
            .get(&checkpoint.owner_ref.sha256)
            .ok_or_else(|| BundleError::Corrupt("owner edges missing".into()))?;
        for reference in dependencies
            .iter()
            .filter(|reference| reference.record_kind == RecordKind::InputManifest)
        {
            if !input_manifests.contains(&reference.sha256) {
                return Err(BundleError::Corrupt("owner input manifest missing".into()));
            }
            let context = read_record::<OwnedInputManifest>(
                namespace,
                reference,
                usage,
                &mut BTreeSet::new(),
                limits,
            )?;
            if !valid_owner(&context) {
                return Err(BundleError::Identity("owner input context".into()));
            }
        }
        let history = crate::operation_history::StoredOwnerRecord::read_namespace(
            namespace,
            &checkpoint,
            pool,
            usage,
            limits,
        )?;
        crate::bundle_commit::validate_document_inputs(history.document(), &input)?;
        memo.remember_owner(
            checkpoint.owner_ref.clone(),
            publication::OwnerProof {
                identity: history.identity(),
                position: history.position(),
                sizing: history.creation_sizing(),
                document: publication::ProjectionRef::new(&checkpoint.document_ref)?,
            },
            limits,
        );
        let keep = active && id == &root.manual_branch_id;
        Ok((checkpoint, keep.then_some(history)))
    };
    let branches = inspect_checkpoints(
        index,
        checkpoints,
        inspect_checkpoint,
        Some(&root.manual_branch_id),
    )?;
    let candidates: Vec<_> = branches
        .keys()
        .filter(|id| **id != root.manual_branch_id)
        .cloned()
        .collect();
    for (branch, binding) in &root.candidate_recovery {
        if index.get(branch) != Some(&binding.checkpoint) {
            return Err(BundleError::Corrupt(
                "candidate recovery checkpoint mismatch".into(),
            ));
        }
    }
    if root.candidate_branch_ids != candidates {
        return Err(BundleError::Corrupt(
            "candidate branch inventory mismatch".into(),
        ));
    }
    let manual = branches
        .get(&root.manual_branch_id)
        .ok_or_else(|| BundleError::Corrupt("manual branch omitted".into()))?;
    if admission.inspection_document()
        != Some(
            manual
                .1
                .as_ref()
                .ok_or_else(|| BundleError::Corrupt("missing manual history".into()))?
                .document(),
        )
        || manual.0.input_manifest_ref != root.input_manifest_ref
    {
        return Err(BundleError::Corrupt(
            "flattened manual checkpoint mismatch".into(),
        ));
    }
    let inventory = SupportInventory {
        required_fields: fields,
        required_kinds: kinds,
        required_apis: manifest.required_apis.clone(),
    };
    let receipts = root
        .receipt_index_ref
        .as_ref()
        .map(|r| {
            read_record::<crate::receipts::ReceiptLedger>(
                namespace,
                r,
                usage,
                &mut BTreeSet::new(),
                limits,
            )
        })
        .transpose()?;
    let issuers = root
        .issuer_state_ref
        .as_ref()
        .map(|r| {
            read_record::<BTreeMap<crate::receipts::IssuerId, crate::receipts::IssuerState>>(
                namespace,
                r,
                usage,
                &mut BTreeSet::new(),
                limits,
            )
        })
        .transpose()?;
    if let Some(ledger) = &receipts {
        for receipt in ledger.detailed.iter().chain(&ledger.retired) {
            if (receipt.project_id != root.project_id
                && !root.origin_project_ids.contains(&receipt.project_id))
                || receipt.generation > root.generation
                || !issuers
                    .as_ref()
                    .is_some_and(|i| i.contains_key(&receipt.id.issuer))
            {
                return Err(BundleError::Corrupt("receipt root/issuer binding".into()));
            }
        }
    }
    Ok(LoadedBundle {
        history_pool: pool.clone(),
        memo,
        admission,
        namespace: namespace_owner,
        limits: profile,
        manifest,
        branches,
        verified,
        inventory,
        receipts,
        issuers,
    })
}

pub(crate) fn bounded_bytes(mut reader: impl Read, limit: u64) -> Result<Vec<u8>, BundleError> {
    let mut bytes = Vec::new();
    let mut chunk = vec![0_u8; 65_536];
    loop {
        let count = reader.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        if (bytes.len() as u64)
            .checked_add(count as u64)
            .is_none_or(|n| n > limit)
        {
            return Err(BundleError::Capacity("bounded read grew"));
        }
        bytes
            .try_reserve_exact(count)
            .map_err(|_| BundleError::Capacity("bounded read allocation"))?;
        bytes.extend_from_slice(&chunk[..count]);
    }
    Ok(bytes)
}

pub(crate) fn support_semantics(raw: &serde_json::Value) -> Result<(), BundleError> {
    match raw {
        serde_json::Value::Object(object) => {
            if let Some(pipeline) = object.get("pipeline_state") {
                if !matches!(pipeline.as_str(), Some("legacy" | "managed_sdr_v1")) {
                    return Err(BundleError::Unsupported(
                        "colour pipeline semantics are unavailable".into(),
                    ));
                }
                for name in ["working", "monitoring", "delivery"] {
                    if matches!(
                        object
                            .get(name)
                            .and_then(|d| d.get("transfer"))
                            .and_then(serde_json::Value::as_str),
                        Some("smpte2084" | "arib_std_b67")
                    ) {
                        return Err(BundleError::Unsupported(
                            "HDR rendering pipeline is unavailable".into(),
                        ));
                    }
                }
            }
            for value in object.values() {
                support_semantics(value)?;
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                support_semantics(value)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Read-only outcome. A quarantined root never authorizes resumption or rewrites.
pub enum RecoveryAssessment {
    Verified(Box<LoadedBundle>),
    Quarantined {
        admission: BundleWriteAdmission,
        reason: String,
        branches: Vec<QuarantinedBranch>,
        verified_document_bytes: Vec<ObjectRef>,
    },
}
#[derive(Debug, Clone)]
pub struct QuarantinedBranch {
    pub branch_id: BranchId,
    pub history_ref: ObjectRef,
    pub reason: String,
}
/// Inspect damaged history independently of intact immutable document bytes.
/// # Errors
/// Refuses unreadable or unsupported envelopes and bounded inspection failures.
pub fn assess(
    path: &Path,
    pool: &crate::operation_history::HistoryPool,
) -> Result<RecoveryAssessment, BundleError> {
    assess_with_limits(path, &StorageLimits::default(), pool)
}
pub(crate) fn assess_with_limits(
    path: &Path,
    limits: &StorageLimits,
    pool: &crate::operation_history::HistoryPool,
) -> Result<RecoveryAssessment, BundleError> {
    let error = match read_with_limits(path, limits.clone(), pool) {
        Ok(loaded) => return Ok(RecoveryAssessment::Verified(Box::new(loaded))),
        Err(error) => error,
    };
    let namespace = ProjectNamespace::inspect(path)?;
    let bytes = namespace
        .read_root()?
        .ok_or_else(|| BundleError::Corrupt("missing root".into()))?;
    let admission =
        BundleWriteAdmission::from_bytes(Some(namespace.identity().resolved_root.clone()), bytes)?;
    admission.require_supported()?;
    let root = admission
        .data
        .file
        .as_ref()
        .and_then(|f| f.studio.as_ref())
        .ok_or_else(|| BundleError::Unsupported("not a Studio bundle".into()))?;
    let usage = &admission.data.usage;
    let index = read_record::<BTreeMap<BranchId, ObjectRef>>(
        &namespace,
        &root.branch_index_ref,
        usage,
        &mut BTreeSet::new(),
        limits,
    )?;
    let mut branches = Vec::new();
    let mut verified_document_bytes = Vec::new();
    for (id, reference) in index.iter() {
        let checkpoint = read_record::<BranchCheckpoint>(
            &namespace,
            reference,
            usage,
            &mut BTreeSet::new(),
            limits,
        )?;
        if checkpoint.branch_id != *id {
            return Err(BundleError::Corrupt("inspection branch identity".into()));
        }
        if read_record::<Document>(
            &namespace,
            &checkpoint.document_ref,
            usage,
            &mut BTreeSet::new(),
            limits,
        )
        .is_ok()
        {
            verified_document_bytes.push(checkpoint.document_ref.clone());
        }
        let history_error = crate::operation_history::StoredOwnerRecord::read_namespace(
            &namespace,
            &checkpoint,
            pool,
            usage,
            limits,
        )
        .err()
        .map(|error| error.to_string());
        if let Some(reason) = history_error {
            branches.push(QuarantinedBranch {
                branch_id: id.clone(),
                history_ref: checkpoint.owner_ref.clone(),
                reason,
            });
        }
    }
    Ok(RecoveryAssessment::Quarantined {
        admission,
        reason: error.to_string(),
        branches,
        verified_document_bytes,
    })
}

#[cfg(any(test, feature = "test-util"))]
thread_local! { static MASKED_API: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) }; }
#[cfg(any(test, feature = "test-util"))]
pub fn without_api_probe<T>(name: &str, run: impl FnOnce() -> T) -> T {
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            MASKED_API.with(|mask| *mask.borrow_mut() = None);
        }
    }
    MASKED_API.with(|mask| *mask.borrow_mut() = Some(name.into()));
    let _reset = Reset;
    run()
}

/// Cross-record binding is checked on fresh open and before root replacement.
#[allow(clippy::too_many_lines)]
pub(super) fn validate_studio_records(
    namespace: &ProjectNamespace,
    root: &crate::bundle::StudioRoot,
    usage: &Arc<Mutex<StorageUsage>>,
    limits: &StorageLimits,
) -> Result<(), BundleError> {
    use crate::review_job::{
        ReviewArtifact, ReviewEvidence, ReviewJob, ReviewRequest, StoredReviewAnnotations,
    };
    use crate::studio_records::{
        FeedbackBatch, FeedbackIndex, FeedbackRevision, RunDeliveryRecord, RunEffectRecord,
        RunEventSegment, RunIndex, RunRequestRecord, RunResultRecord, RunSnapshotRecord,
        RunUsageRecord, VersionIndex,
    };
    macro_rules! load {
        ($ty:ty, $reference:expr) => {
            read_record::<$ty>(namespace, $reference, usage, &mut BTreeSet::new(), limits)?
        };
    }
    if let Some(reference) = &root.pending_rulebook_ref {
        let proposal = load!(crate::editorial::RulebookProposal, reference);
        if proposal.proposed_by.project != root.project_id
            || proposal.parent != root.approved_rulebook_ref
        {
            return Err(BundleError::Corrupt("rulebook proposal binding".into()));
        }
    }
    if let Some(reference) = &root.approved_rulebook_ref {
        let revision = load!(crate::editorial::RulebookRevision, reference);
        let crate::editorial::RulebookApprover::ProjectOwner(project) = &revision.approved_by;
        if project != &root.project_id && !root.origin_project_ids.contains(project) {
            return Err(BundleError::Corrupt("rulebook approval project".into()));
        }
        let proposal = load!(crate::editorial::RulebookProposal, &revision.proposal_ref);
        if &proposal.proposed_by.project != project
            || proposal.parent != revision.parent
            || revision.rules.last() != Some(&proposal.rule)
        {
            return Err(BundleError::Corrupt("rulebook approval proposal".into()));
        }
    }
    let versions = if let Some(r) = &root.version_index_ref {
        Some(load!(VersionIndex, r))
    } else {
        None
    };
    if let Some(reference) = &root.active_review_ref {
        let job = load!(ReviewJob, reference);
        let descriptor = versions
            .as_ref()
            .and_then(|index| index.snapshots.get(&job.token.snapshot.version))
            .ok_or_else(|| BundleError::Corrupt("active review version missing".into()))?;
        let request = load!(ReviewRequest, &job.request_ref);
        request.validate_snapshot(descriptor)?;
        if job.token.project != root.project_id
            || job.token.snapshot != request.snapshot
            || job
                .stage
                .as_ref()
                .is_some_and(|stage| stage.byte_limit != request.byte_limit)
        {
            return Err(BundleError::Corrupt("active review binding".into()));
        }
        if let Some(reference) = &job.artifact_ref {
            let index = descriptor
                .review_evidence_ref
                .as_ref()
                .ok_or_else(|| BundleError::Corrupt("active review evidence missing".into()))?;
            let index = load!(ReviewEvidence, index);
            if index.artifacts().next_back() != Some(reference) {
                return Err(BundleError::Corrupt(
                    "active review evidence binding".into(),
                ));
            }
            let artifact = load!(ReviewArtifact, reference);
            if artifact.job != job.token.job
                || artifact.generation != job.token.generation
                || artifact.request_ref != job.request_ref
            {
                return Err(BundleError::Corrupt(
                    "active review artifact generation".into(),
                ));
            }
        }
    }
    if root
        .stopped_review
        .as_ref()
        .is_some_and(|token| token.project != root.project_id)
    {
        return Err(BundleError::Corrupt("stopped review project".into()));
    }
    if let Some(index) = &versions {
        for descriptor in index.snapshots.values() {
            let checkpoint = load!(BranchCheckpoint, &descriptor.checkpoint_ref);
            if descriptor.key.project != root.project_id
                && !root.origin_project_ids.contains(&descriptor.key.project)
            {
                return Err(BundleError::Identity("snapshot origin project".into()));
            }
            if checkpoint.head_id != descriptor.key.head
                || checkpoint.document_ref != descriptor.document_ref
                || checkpoint.document_ref.sha256 != descriptor.key.document_hash
                || checkpoint.input_manifest_ref != descriptor.input_manifest_ref
                || checkpoint.owner_ref != descriptor.owner_ref
                || checkpoint.identity != descriptor.identity
            {
                return Err(BundleError::Corrupt("snapshot checkpoint binding".into()));
            }
            if let Some(reference) = &descriptor.audit_ref {
                let audit = load!(crate::editorial::EditorialAudit, reference);
                crate::editorial_store::validate_editorial_binding(descriptor, &audit)?;
            }
            if let Some(reference) = &descriptor.review_annotations_ref {
                let annotations = load!(StoredReviewAnnotations, reference);
                if annotations.0.snapshot.0 != descriptor.identity.digest() {
                    return Err(BundleError::Corrupt(
                        "review annotation version binding".into(),
                    ));
                }
            }
            if let Some(reference) = &descriptor.review_evidence_ref {
                let index = load!(ReviewEvidence, reference);
                let mut profiles = Vec::new();
                for reference in index.receipts() {
                    let receipt = load!(crate::review_job::ReviewReceipt, reference);
                    let artifact = load!(ReviewArtifact, &receipt.key.artifact_ref);
                    let request = load!(ReviewRequest, &receipt.key.request_ref);
                    let expectations = load!(
                        crate::review_job::StoredReviewExpectations,
                        &request.expectations_ref
                    );
                    let audit_ref = receipt
                        .key
                        .audit_ref
                        .as_ref()
                        .ok_or_else(|| BundleError::Corrupt("review receipt audit".into()))?;
                    let audit = load!(crate::editorial::EditorialAudit, audit_ref);
                    crate::review_job::validate_version_receipt(
                        descriptor,
                        &index,
                        &receipt,
                        &artifact,
                        &request,
                        &expectations.0,
                        &audit,
                        &mut profiles,
                    )?;
                }
                for reference in index.artifacts() {
                    let artifact = load!(ReviewArtifact, reference);
                    let request = load!(ReviewRequest, &artifact.request_ref);
                    request.validate_snapshot(descriptor)?;
                    if artifact.snapshot != descriptor.key
                        || artifact.media_ref.byte_length > request.byte_limit
                    {
                        return Err(BundleError::Corrupt(
                            "review evidence version binding".into(),
                        ));
                    }
                }
            }
            if let Some(reference) = &descriptor.editorial_rationale_ref {
                let rationale = load!(crate::editorial::EditorialRationale, reference);
                if rationale.0.snapshot != descriptor.key {
                    return Err(BundleError::Corrupt(
                        "editorial rationale version binding".into(),
                    ));
                }
            }
        }
    }
    let runs = if let Some(r) = &root.run_index_ref {
        Some(load!(RunIndex, r))
    } else {
        None
    };
    if let Some(index) = &runs {
        let receipts = root
            .receipt_index_ref
            .as_ref()
            .map(|reference| {
                read_record::<crate::receipts::ReceiptLedger>(
                    namespace,
                    reference,
                    usage,
                    &mut BTreeSet::new(),
                    limits,
                )
            })
            .transpose()?;
        let mut seen_commands = BTreeSet::new();
        for (id, cuts) in &index.orchestration {
            let mut previous = None;
            let mut previous_snapshot: Option<
                StorageReservation<crate::orchestration_records::OrchestrationRecord>,
            > = None;
            for cut in cuts {
                if cut.receipt.envelope.project != root.project_id
                    && !root
                        .origin_project_ids
                        .contains(&cut.receipt.envelope.project)
                {
                    return Err(BundleError::Identity("orchestration origin project".into()));
                }
                let snapshot = load!(
                    crate::orchestration_records::OrchestrationRecord,
                    &cut.snapshot
                );
                let segment = load!(
                    crate::orchestration_records::OrchestrationRecord,
                    &cut.segment
                );
                snapshot.validate_retained_base(
                    previous
                        .map(|cut: &crate::orchestration_commit::PublishedRunCut| &cut.snapshot),
                )?;
                let update = cut.validate_cut(id, &snapshot, &segment, previous)?;
                if let Some(previous) = previous_snapshot.as_ref() {
                    let crate::orchestration_records::OrchestrationPayload::Snapshot(before) =
                        &previous.payload
                    else {
                        return Err(BundleError::HistoryChanged);
                    };
                    crate::orchestration_commit::validate_projection_successor(
                        before,
                        update.projection(),
                    )
                    .map_err(|_| {
                        BundleError::Corrupt(
                            "stored run consent or append-only audit changed".into(),
                        )
                    })?;
                }
                previous_snapshot = Some(snapshot);
                let command = cut.metadata_envelope.receipt_envelope(
                    &crate::studio_records::MetadataUpdate {
                        expected_root_generation: update.envelope().expected_generation,
                        change: crate::studio_records::MetadataChange::OrchestrationUpdate {
                            transition: Box::new(update),
                            consume_batch: cut.consumed_batch.clone(),
                        },
                    },
                )?;
                let receipt = receipts
                    .as_ref()
                    .and_then(|ledger| {
                        ledger
                            .detailed
                            .iter()
                            .chain(&ledger.retired)
                            .find(|receipt| receipt.id == command.id)
                    })
                    .ok_or_else(|| {
                        BundleError::Corrupt("orchestration cut has no owner receipt".into())
                    })?;
                if !seen_commands.insert(command.id.clone())
                    || receipt.generation != cut.receipt.generation
                    || receipt.generation > root.generation
                    || receipt.digest != command.digest()?
                {
                    return Err(BundleError::Corrupt(
                        "orchestration durable receipt binding".into(),
                    ));
                }
                if let Some(batch) = &cut.consumed_batch {
                    let feedback_ref = root.feedback_index_ref.as_ref().ok_or_else(|| {
                        BundleError::Corrupt("orchestration feedback index missing".into())
                    })?;
                    let feedback = load!(FeedbackIndex, feedback_ref);
                    if feedback
                        .batches
                        .get(batch)
                        .and_then(|batch| batch.consumed_by.as_ref())
                        .is_none_or(|run| run.0 != id.0)
                    {
                        return Err(BundleError::Corrupt(
                            "orchestration atomic feedback consumption".into(),
                        ));
                    }
                }
                previous = Some(cut);
            }
            if let Some(reference) = index.cumulative.get(id) {
                let last = cuts
                    .last()
                    .ok_or_else(|| BundleError::Corrupt("missing semantic run cut".into()))?;
                if reference != &last.snapshot {
                    let base = load!(
                        crate::orchestration_records::OrchestrationRecord,
                        &last.snapshot
                    );
                    let current =
                        load!(crate::orchestration_records::OrchestrationRecord, reference);
                    current.validate_retained_base(Some(&last.snapshot))?;
                    let (
                        crate::orchestration_records::OrchestrationPayload::Snapshot(base),
                        crate::orchestration_records::OrchestrationPayload::Snapshot(current),
                    ) = (&base.payload, &current.payload)
                    else {
                        return Err(BundleError::HistoryChanged);
                    };
                    crate::orchestration_cumulative::validate_snapshot(base, current, |r| {
                        Ok((*load!(crate::orchestration_records::OrchestrationRecord, r)).clone())
                    })?;
                }
            }
        }
        for run in index.runs.values() {
            macro_rules! run_records {
                ($refs:expr, $ty:ty, $field:ident) => {
                    for r in $refs {
                        let record = load!($ty, r);
                        if record.$field != run.run_id {
                            return Err(BundleError::Identity(
                                "orchestration record run binding".into(),
                            ));
                        }
                    }
                };
            }
            for r in &run.snapshot_refs {
                let record = load!(RunSnapshotRecord, r);
                if record.view.run_id != run.run_id {
                    return Err(BundleError::Identity("run snapshot binding".into()));
                }
            }
            run_records!(&run.event_segment_refs, RunEventSegment, run_id);
            run_records!(&run.effect_refs, RunEffectRecord, run_id);
            run_records!(&run.request_refs, RunRequestRecord, run_id);
            run_records!(&run.delivery_refs, RunDeliveryRecord, run_id);
            run_records!(&run.result_refs, RunResultRecord, run_id);
            run_records!(&run.usage_refs, RunUsageRecord, run_id);
        }
    }
    if let Some(reference) = &root.feedback_index_ref {
        let feedback = load!(FeedbackIndex, reference);
        for (comment, revisions) in &feedback.revisions {
            let mut previous = None;
            for (ordinal, reference) in revisions.iter().enumerate() {
                let revision = load!(FeedbackRevision, reference);
                if revision.comment_id != *comment
                    || revision.revision != ordinal as u64 + 1
                    || revision.predecessor.as_ref() != previous
                {
                    return Err(BundleError::Corrupt("feedback revision chain".into()));
                }
                if versions
                    .as_ref()
                    .and_then(|v| v.snapshots.get(&revision.anchor.snapshot.version))
                    .is_none_or(|d| d.key != revision.anchor.snapshot)
                {
                    return Err(BundleError::Corrupt("feedback snapshot binding".into()));
                }
                let (text, _text_charge) =
                    read_bytes(namespace, &revision.original_text_ref, usage, limits)?;
                std::str::from_utf8(&text).map_err(|e| BundleError::Corrupt(e.to_string()))?;
                let (strokes, _strokes_charge) =
                    read_bytes(namespace, &revision.strokes_ref, usage, limits)?;
                crate::receipts::validate_strokes(&strokes, limits.comment_points)?;
                if let Some(voice) = &revision.voice_ref
                    && feedback
                        .notes
                        .get(&voice.note_id)
                        .is_none_or(|saved| !voice.matches_note(saved))
                {
                    return Err(BundleError::Corrupt("feedback voice binding".into()));
                }
                previous = Some(reference);
            }
        }
        for (id, submitted) in &feedback.batches {
            let batch = load!(FeedbackBatch, &submitted.batch_ref);
            if &batch.batch_id != id
                || batch.revision_refs.iter().any(|r| {
                    !feedback
                        .revisions
                        .values()
                        .flatten()
                        .any(|known| known == r)
                })
            {
                return Err(BundleError::Corrupt(
                    "submitted batch revision binding".into(),
                ));
            }
            if submitted.consumed_by.as_ref().is_some_and(|id| {
                runs.as_ref().is_none_or(|index| {
                    !index.runs.contains_key(id)
                        && !index.orchestration.keys().any(|run| run.0 == id.0)
                })
            }) {
                return Err(BundleError::Corrupt("batch consumption run binding".into()));
            }
        }
    }
    Ok(())
}
