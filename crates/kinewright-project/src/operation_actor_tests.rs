use super::*;
use crate::operation_history::{CreationSizing, PoolLimits};
use kinewright_core::{
    Operation, Track, TrackId, TrackKind,
    undo::{Charge, RoleBounds},
};

struct Proof;
fn origin() -> CreationOrigin {
    CreationOrigin {
        branch: BranchId::fresh().unwrap(),
        batch: BatchId::fresh().unwrap(),
    }
}
fn document() -> Document {
    Document {
        tracks: vec![Track {
            name: None,
            id: TrackId(1),
            kind: TrackKind::Audio,
            sync_lock: false,
            clips: vec![],
        }],
        ..Document::default()
    }
}
fn lock(value: bool) -> Operation {
    Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: value,
    }
}
fn locked(core: &Core) -> bool {
    match core.request(Command::Query(Query::Document)).unwrap() {
        Event::QueryResult(QueryResult::Document(document)) => document.tracks[0].sync_lock,
        other => panic!("DOCUMENT_QUERY_MUST_RETURN_DOCUMENT: {other:?}"),
    }
}
fn small(pool: &HistoryPool, role: Role) -> Core {
    let origin = origin();
    let owner = OwnerHistory::measured(
        pool,
        role,
        role.policy(),
        &origin,
        RoleBounds {
            step_cap: 1,
            ..role.bounds()
        },
        || Ok(document()),
    )
    .unwrap();
    Core::spawn_owner(owner, origin.branch, TimelineRevision::default()).unwrap()
}
#[test]
fn capture_keeps_its_state_without_stopping_live_folds() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = small(&pool, Role::Ordinary);
    core.request(Command::Do(lock(true))).unwrap();
    let before = core.export_history().unwrap();
    let identity = before.identity().unwrap();
    for i in 0..12 {
        core.request(Command::Do(lock(i % 2 != 0))).unwrap();
    }
    assert_eq!(
        before.identity().unwrap(),
        identity,
        "INFLIGHT_CAPTURE_STAYS_IMMUTABLE_ACROSS_FOLDS"
    );
    assert_eq!(
        core.export_history().unwrap().history().undo.len(),
        1,
        "CAPTURE_NEVER_BLOCKS_FOLD"
    );
    assert_eq!(
        pool.lease_counts(Role::Ordinary).unwrap().1,
        3,
        "CAPTURE_AND_INDEPENDENT_READ_ARE_CHARGED"
    );
}
#[test]
fn revision_token_survives_a_history_capacity_refusal() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = small(&pool, Role::Task);
    core.request(Command::Do(lock(true))).unwrap();
    let before = core.export_history().unwrap();
    let token = Some(CommandToken(71));
    let refused = core
        .request(Command::DoIfRevision {
            expected: TimelineRevision(1),
            operation: lock(false),
            token,
        })
        .unwrap_err();
    assert_eq!(
        refused.token, token,
        "HISTORY_REFUSAL_PRESERVES_CORRELATION_TOKEN"
    );
    assert!(
        matches!(
            refused.error,
            Error::History(HistoryError::History(
                kinewright_core::undo::Error::HistoryFull
            ))
        ),
        "TASK_LIMIT_IS_A_TYPED_REFUSAL"
    );
    assert_eq!(
        core.export_history().unwrap().identity().unwrap(),
        before.identity().unwrap(),
        "ACTOR_CAPACITY_REFUSAL_CHANGES_NOTHING"
    );
}
#[test]
fn consent_capacity_preflight_touches_no_document_and_preserves_the_cut() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = small(&pool, Role::Task);
    core.check_batch_capacity(&[lock(true)]).unwrap();
    core.request(Command::Do(lock(true))).unwrap();
    let before = core.change_id().unwrap();
    let phases = core.counters().unwrap();
    assert!(
        matches!(
            core.check_batch_capacity(&[lock(false)]),
            Err(Error::History(HistoryError::History(
                kinewright_core::undo::Error::HistoryFull
            )))
        ),
        "CONSENT_REFUSES_EXHAUSTED_EXECUTOR_STEP_ROOM"
    );
    let after = core.counters().unwrap();
    assert_eq!(
        after.0.since(phases.0).document_copies,
        0,
        "CONSENT_CAPACITY_PREFLIGHT_COPIES_NO_DOCUMENT"
    );
    assert_eq!(
        after.0.since(phases.0).exact_measurements,
        0,
        "CONSENT_CAPACITY_PREFLIGHT_MEASURES_NO_DOCUMENT"
    );
    assert_eq!(
        core.change_id().unwrap(),
        before,
        "CONSENT_CAPACITY_PREFLIGHT_CHANGES_NO_ACCEPTED_STATE"
    );
    core.request(Command::Undo).unwrap();
    core.check_batch_capacity(&[lock(false)]).unwrap();
}
#[cfg(target_os = "linux")]
#[test]
fn explicit_close_retires_a_sealed_view_using_its_existing_cut() {
    let temp = kinewright_media::test_support::TempDirectory::new_in(
        &kinewright_media::test_support::workspace_target_dir(),
        "closed-sealed-history",
    );
    let pool = HistoryPool::new(PoolLimits::default());
    let core = Core::spawn(&pool, Role::Ordinary, origin(), document()).unwrap();
    let mut owner = crate::editing_session::Ja1EditingSession::new(
        temp.root(),
        &core,
        crate::storage_budget::StorageLimits::default(),
    )
    .unwrap();
    assert!(owner.close_originating_source().unwrap());
    let attachment = crate::ProjectAttachment::new(&core).unwrap();
    let cut = attachment.capture().unwrap();
    attachment.seal(&cut).unwrap();
    owner
        .retire_closed_history()
        .expect("EXPLICIT_CLOSE_RETIRES_ALREADY_SEALED_VIEW");
    assert!(
        matches!(core.change_id(), Err(Error::Retired)),
        "CLOSED_SEALED_VIEW_HAS_NO_HISTORY"
    );
    assert_eq!(
        pool.lease_counts(Role::Ordinary).unwrap().0,
        0,
        "CLOSED_SEALED_VIEW_RELEASES_ITS_FULL_LEASE"
    );
}
#[test]
fn no_op_close_advances_position_and_default_recorder_is_disabled() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = small(&pool, Role::Ordinary);
    let before = core.change_id().unwrap();
    core.close_gesture().unwrap();
    let after = core.change_id().unwrap();
    assert_eq!(
        after.position.position,
        before.position.position + 1,
        "ACTOR_NOOP_CLOSE_ADVANCES_POSITION"
    );
    assert_eq!(
        after.revision, before.revision,
        "ACTOR_NOOP_CLOSE_DOES_NOT_CHANGE_TIMELINE"
    );
    assert_eq!(
        core.export_history().unwrap().history().undo.len(),
        0,
        "ACTOR_NOOP_CLOSE_LEAVES_STACKS_EMPTY"
    );
    assert!(
        matches!(core.operations(true), Err(Error::RecorderDisabled)),
        "PRODUCT_ACTOR_HAS_NO_IMPLICIT_RECORDER"
    );
}
#[test]
fn frozen_installs_preserve_original_command_keys_and_invalidate_old_cuts() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = small(&pool, Role::Task);
    core.request(Command::Do(lock(true))).unwrap();
    let selected = core.export_history().unwrap();
    let original_key = selected.history().undo[0].commands()[0].id;
    core.request(Command::Undo).unwrap();
    core.request(Command::Do(lock(false))).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let cut = attachment.freeze(&Proof).unwrap();
    attachment
        .install_snapshot(&Proof, cut, selected.validate().unwrap())
        .unwrap();
    assert!(
        matches!(attachment.resume(&Proof, cut), Err(Error::CaptureChanged)),
        "INSTALL_INVALIDATES_OLD_ATTACHMENT_CUT"
    );
    let current = attachment.freeze(&Proof).unwrap();
    assert!(
        current.change.position.epoch > original_key.epoch,
        "ACTOR_INSTALL_STARTS_A_NEW_EPOCH"
    );
    assert_eq!(
        core.export_history().unwrap().history().undo[0].commands()[0].id,
        original_key,
        "ACTOR_INSTALL_DOES_NOT_REKEY_RETAINED_COMMANDS"
    );
    attachment.resume(&Proof, current).unwrap();
    assert!(locked(&core), "ACTOR_INSTALLED_SELECTED_DOCUMENT");
    core.request(Command::Undo).unwrap();
    assert!(
        !locked(&core),
        "ACTOR_UNDO_AFTER_INSTALL_USES_SELECTED_HISTORY"
    );
}
#[test]
fn retiring_acknowledges_actual_lease_release_with_stale_handles_alive() {
    let sizing = CreationSizing {
        kind: crate::operation_history::CreationKind::Task,
        baseline_live: kinewright_core::undo::document_capacity_bytes(&document()).unwrap(),
        baseline_owners: 0,
        initial_batch: Charge::default(),
    };
    // Determine the actual baseline owner's charge through the same factory.
    let probe_pool = HistoryPool::new(PoolLimits::default());
    let probe = OwnerHistory::new(
        &probe_pool,
        Role::Task,
        Role::Task.policy(),
        &origin(),
        || Ok(document()),
    )
    .unwrap();
    let sizing = CreationSizing {
        baseline_owners: probe.creation_sizing().baseline_owners,
        ..sizing
    };
    let retained = sizing.limits().unwrap().envelope.retained;
    drop(probe);
    let pool = HistoryPool::new(PoolLimits {
        retained: [0, 2 * retained, 0],
        peak: [0, 2 * retained + (168 << 20), 0],
        workspace: 168 << 20,
    });
    let core = Core::spawn(&pool, Role::Task, origin(), document()).unwrap();
    let stale = core.clone();
    let retained_document = match core.request(Command::Query(Query::Document)).unwrap() {
        Event::QueryResult(QueryResult::Document(document)) => document,
        other => panic!("DOCUMENT_QUERY_MUST_RETURN_DOCUMENT: {other:?}"),
    };
    let weak_document = Arc::downgrade(&retained_document);
    drop(retained_document);
    assert!(
        matches!(
            Core::spawn(&pool, Role::Task, origin(), document()),
            Err(Error::History(HistoryError::PoolFull(Role::Task)))
        ),
        "FULL_TASK_POOL_REFUSES_BEFORE_START"
    );
    let attachment = core.attach(&Proof).unwrap();
    let cut = attachment.freeze(&Proof).unwrap();
    attachment.retire(&Proof, cut).unwrap();
    assert!(
        weak_document.upgrade().is_none(),
        "RETIRE_ACK_DROPS_TASK_DOCUMENTS"
    );
    assert_eq!(
        pool.usage(Role::Task).unwrap(),
        (0, 0),
        "RETIRE_ACK_FOLLOWS_HISTORY_LEASE_DESTRUCTION"
    );
    assert!(
        matches!(
            stale.request(Command::Query(Query::Document)),
            Err(Refusal {
                error: Error::Retired,
                ..
            })
        ),
        "STALE_TASK_HANDLES_RETAIN_NO_HISTORY"
    );
    let next = Core::spawn(&pool, Role::Task, origin(), document())
        .expect("NEXT_TASK_ADMITTED_IMMEDIATELY_AFTER_RETIRE_ACK");
    let next_attachment = next.attach(&Proof).unwrap();
    let cut = next_attachment.freeze(&Proof).unwrap();
    next_attachment.retire(&Proof, cut).unwrap();
}

#[test]
fn warm_actor_edit_copies_one_document_and_measures_neither_document_nor_owner() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = Core::spawn(&pool, Role::Ordinary, origin(), document()).unwrap();
    core.request(Command::Do(lock(true))).unwrap();
    let (core_before, owner_before) = core.counters().unwrap();
    core.request(Command::Do(lock(false))).unwrap();
    let (core_after, owner_after) = core.counters().unwrap();
    let phases = core_after.since(core_before);
    let owners = owner_after.since(owner_before);
    assert_eq!(
        phases.document_copies, 1,
        "ACTOR_WARM_EDIT_ONE_DOCUMENT_COPY"
    );
    assert_eq!(
        phases.exact_measurements, 0,
        "ACTOR_WARM_EDIT_ZERO_EXACT_MEASUREMENTS"
    );
    assert_eq!(
        owners.owner_identity_hashes, 0,
        "ACTOR_WARM_EDIT_NO_OWNER_HASH"
    );
    assert_eq!(
        owners.document_scans, 0,
        "ACTOR_WARM_EDIT_NO_OWNER_DOCUMENT_SCAN"
    );
    assert_eq!(
        owners.seed_map_copies, 0,
        "ACTOR_WARM_EDIT_NO_SEED_MAP_COPY"
    );
}

#[test]
fn explicit_activity_recorder_and_applied_delta_have_separate_leased_readers() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = Core::spawn_recording(&pool, Role::Task, origin(), document()).unwrap();
    core.request(Command::Do(lock(true))).unwrap();
    core.request(Command::Do(lock(false))).unwrap();
    core.request(Command::Undo).unwrap();
    let activity = core.operations(true).unwrap();
    let applied = core.operations(false).unwrap();
    assert_eq!(
        &*activity,
        &[lock(true), lock(false)],
        "RECORDER_KEEPS_COMPLETE_ACTIVITY"
    );
    assert_eq!(
        &*applied,
        &[lock(true)],
        "APPLIED_READER_EXCLUDES_UNDONE_COMMAND"
    );
    assert_eq!(
        pool.lease_counts(Role::Task).unwrap().0,
        3,
        "RETAINED_OPERATION_READERS_KEEP_THEIR_OWN_LEASES"
    );
}

fn context() -> CommandContext {
    CommandContext {
        creation: origin(),
        inputs: vec![],
        approval: None,
        transition: None,
    }
}
#[test]
fn prepared_task_update_is_atomic_and_releases_its_working_lease_before_ack() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = Core::spawn(&pool, Role::Task, origin(), document()).unwrap();
    let live_usage = pool.usage(Role::Task).unwrap().0;
    let attachment = core.attach(&Proof).unwrap();
    let cut = attachment.freeze(&Proof).unwrap();
    let action = crate::operation_protocol::Action::Do {
        operations: vec![lock(true)],
        gesture: None,
    };
    let prepared = attachment.prepare(&Proof, cut, action, context()).unwrap();
    assert_eq!(
        pool.lease_counts(Role::Task).unwrap().0,
        2,
        "PREPARATION_USES_ONE_WORKING_HOLDER"
    );
    assert!(!locked(&core), "PREPARATION_LEAVES_LIVE_DOCUMENT_UNCHANGED");
    assert_eq!(
        attachment.freeze(&Proof).unwrap(),
        cut,
        "PREPARATION_LEAVES_LIVE_IDENTITY_UNCHANGED"
    );
    let selected = prepared.identity().unwrap();
    let change = attachment.commit_prepared(&Proof, cut, prepared).unwrap();
    assert_eq!(
        change.position.epoch, cut.change.position.epoch,
        "PUBLISHED_EDIT_DOES_NOT_INSTALL_ANOTHER_EPOCH"
    );
    assert_eq!(
        pool.usage(Role::Task).unwrap().0,
        live_usage,
        "COMMIT_ACK_FOLLOWS_WORKING_LEASE_RELEASE"
    );
    let installed = attachment.freeze(&Proof).unwrap();
    assert_eq!(
        installed.identity(),
        selected,
        "COMMITTED_IDENTITY_EQUALS_PUBLISHED_PROSPECTIVE_IDENTITY"
    );
    attachment.resume(&Proof, installed).unwrap();
    assert!(locked(&core), "PUBLISHED_PREPARED_DOCUMENT_BECOMES_LIVE");
}
#[test]
fn candidate_staging_preserves_earlier_commands_and_the_live_creation_room() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = Core::spawn(&pool, Role::Candidate, origin(), document()).unwrap();
    let original = core.export_history().unwrap().creation_sizing();
    let live_usage = pool.usage(Role::Candidate).unwrap().0;
    core.request(Command::Do(lock(true))).unwrap();
    let first = core.export_history().unwrap().history().undo[0].commands()[0].id;
    let attachment = core.attach(&Proof).unwrap();
    for value in [false, true] {
        let cut = attachment.freeze(&Proof).unwrap();
        let prepared = attachment
            .prepare_merge(&Proof, cut, vec![lock(value)], context())
            .unwrap();
        assert!(
            pool.usage(Role::Candidate).unwrap().0 < 2 * live_usage,
            "CANDIDATE_STAGING_USES_MEASURED_DELTA_ROOM"
        );
        let identity = prepared.identity().unwrap();
        attachment.commit_prepared(&Proof, cut, prepared).unwrap();
        assert_eq!(
            pool.usage(Role::Candidate).unwrap().0,
            live_usage,
            "CANDIDATE_LIVE_LEASE_NEVER_GROWS"
        );
        let current = attachment.freeze(&Proof).unwrap();
        assert_eq!(
            current.identity(),
            identity,
            "CANDIDATE_PUBLISHED_IDENTITY_USES_LIVE_DESCRIPTOR"
        );
        attachment.resume(&Proof, current).unwrap();
    }
    let snapshot = core.export_history().unwrap();
    assert_eq!(
        snapshot.creation_sizing(),
        original,
        "CANDIDATE_COMMIT_KEEPS_IMMUTABLE_CREATION_ROOM"
    );
    let keys: Vec<_> = snapshot
        .history()
        .undo
        .iter()
        .flat_map(|s| s.commands().iter().map(|c| c.id))
        .collect();
    assert_eq!(keys.len(), 3, "CANDIDATE_MERGE_KEEPS_FULL_APPLIED_PREFIX");
    assert_eq!(
        keys[0], first,
        "CANDIDATE_MERGE_NEVER_REKEYS_PRIOR_COMMANDS"
    );
    assert!(
        keys.windows(2).all(|pair| pair[0] < pair[1]),
        "CANDIDATE_MERGE_ACCEPTS_FRESH_KEYS_IN_ORDER"
    );
}
#[test]
fn refused_private_update_changes_nothing_and_releases_its_lease() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = Core::spawn(&pool, Role::Task, origin(), document()).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let cut = attachment.freeze(&Proof).unwrap();
    let before = pool.usage(Role::Task).unwrap();
    let action = crate::operation_protocol::Action::Do {
        operations: vec![Operation::RemoveTrack { track: TrackId(99) }],
        gesture: None,
    };
    assert!(
        attachment.prepare(&Proof, cut, action, context()).is_err(),
        "INVALID_PREPARED_EDIT_IS_REFUSED"
    );
    assert_eq!(
        pool.usage(Role::Task).unwrap(),
        before,
        "REFUSED_PREVIEW_RELEASES_ALL_WORKING_MEMORY"
    );
    assert_eq!(
        attachment.freeze(&Proof).unwrap(),
        cut,
        "REFUSED_PREPARED_EDIT_PRESERVES_COMPLETE_LIVE_STATE"
    );
}
#[cfg(target_os = "linux")]
#[test]
fn prospective_candidate_record_opens_with_the_original_live_descriptor_before_commit() {
    use crate::{
        bundle_copy::SessionStore,
        operation_history::{CreationKind, StoredOwnerRecord},
        storage_budget::StorageLimits,
    };
    let temp = kinewright_media::test_support::TempDirectory::new_in(
        &kinewright_media::test_support::workspace_target_dir(),
        "hx-prepared-owner",
    );
    let mut session = SessionStore::create(temp.root(), StorageLimits::default()).unwrap();
    let pool = HistoryPool::new(PoolLimits::default());
    let core = Core::spawn(&pool, Role::Candidate, origin(), document()).unwrap();
    core.request(Command::Do(lock(true))).unwrap();
    let descriptor = core.export_history().unwrap().creation_sizing();
    let attachment = core.attach(&Proof).unwrap();
    let cut = attachment.freeze(&Proof).unwrap();
    let prepared = attachment
        .prepare_merge(&Proof, cut, vec![lock(false)], context())
        .unwrap();
    let expected = prepared.identity().unwrap();
    let record = prepared.persist(session.store_mut(), |_| Ok(None)).unwrap();
    let reader_pool = HistoryPool::new(PoolLimits::default());
    let opened = StoredOwnerRecord::read(
        session.store(),
        &record.reference,
        &reader_pool,
        Role::Candidate,
    )
    .unwrap()
    .open()
    .unwrap();
    assert_eq!(
        opened.creation_sizing(),
        descriptor,
        "PREPARED_RECORD_REOPENS_WITH_ORIGINAL_LIVE_SIZING"
    );
    assert_eq!(
        opened.creation_sizing().kind,
        CreationKind::LiveCandidate,
        "STAGING_RECORD_CANNOT_SHRINK_LIVE_CANDIDATE_ROOM"
    );
    assert_eq!(
        opened.identity().unwrap(),
        expected,
        "PREPARED_RECORD_IDENTITY_SURVIVES_COLD_OPEN"
    );
    assert!(
        locked(&core),
        "PERSISTING_PREVIEW_DOES_NOT_MUTATE_LIVE_CORE"
    );
    attachment.commit_prepared(&Proof, cut, prepared).unwrap();
    assert_eq!(
        attachment.freeze(&Proof).unwrap().identity(),
        expected,
        "PUBLICATION_AND_COMMIT_NAME_THE_SAME_OWNER_STATE"
    );
}

fn producer_lease(
    core: &Core,
    branch: BranchId,
    sequence: u64,
) -> crate::operation_protocol::Lease {
    use crate::{
        bundle_records::{HeadId, ProjectId},
        operation_protocol::{Lease, Seed, StreamState},
        receipts::IssuerId,
    };
    let snapshot = core.export_history().unwrap();
    let identity = snapshot.identity().unwrap();
    Lease {
        state: StreamState::installed(Seed {
            project: ProjectId::fresh().unwrap(),
            branch,
            attachment_epoch: sequence,
            installed: identity,
        })
        .unwrap(),
        snapshot: identity,
        next_key: core.change_id().unwrap().position,
        issuer: IssuerId(format!("{sequence:032x}")),
        next_issuer_sequence: 1,
        generation: sequence,
        client: "gui".into(),
        token: "test-authority".into(),
        switch_generation: 1,
        owner_epoch: 1,
        anchor_head: HeadId::fresh().unwrap(),
        inputs: crate::operation_inputs::ManualInputs::fixture()
            .reference()
            .clone(),
        parent_identity: None,
        namespace_name: None,
    }
}
fn pending_receipts(permit: &ManualPermit) -> Vec<crate::operation_protocol::Receipt> {
    let mut stream = permit.pending().unwrap().into_iter();
    stream
        .by_ref()
        .map(|encoded| {
            let message = encoded.decode().unwrap();
            crate::operation_protocol::Receipt {
                additional_batches: message.folded.len() as u64,
                id: message.id.clone(),
                sequence: message.sequence,
                accepted: message.accepted,
                tip: message.tip,
                command: message.digest().unwrap(),
            }
        })
        .collect()
}
#[test]
fn manual_actor_fences_raw_handles_and_stale_permits_without_changing_pending_work() {
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let core = Core::spawn(&pool, Role::Ordinary, origin.clone(), document()).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let live = Arc::new(AtomicBool::new(true));
    let permit = attachment
        .manual_permit(
            &Proof,
            None,
            producer_lease(&core, origin.branch.clone(), 1),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::clone(&live),
        )
        .unwrap();
    let token = Some(CommandToken(19));
    assert_eq!(
        core.request(Command::DoIfRevision {
            expected: TimelineRevision(0),
            operation: lock(true),
            token
        })
        .unwrap_err(),
        Refusal {
            error: Error::MutationRefused(CoreMutationRefusal::ManualPermitRequired),
            token,
        },
        "RAW_HANDLE_CANNOT_BYPASS_ACTOR_PRODUCER"
    );
    permit.request(Command::Do(lock(true))).unwrap();
    let receipts = pending_receipts(&permit);
    let cut = attachment.freeze(&Proof).unwrap();
    assert!(
        matches!(
            permit.request(Command::Undo).unwrap_err().error,
            Error::MutationRefused(CoreMutationRefusal::Frozen)
        ),
        "FREEZE_FENCES_CURRENT_PERMIT"
    );
    assert_eq!(
        pending_receipts(&permit),
        receipts,
        "FREEZE_PRESERVES_ORIGINAL_PENDING_IDENTITIES"
    );
    attachment
        .acknowledge_manual(&Proof, &permit, receipts)
        .unwrap();
    let replacement = attachment
        .manual_permit(
            &Proof,
            Some(cut),
            producer_lease(&core, origin.branch, 2),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::clone(&live),
        )
        .unwrap();
    assert!(
        matches!(
            permit.request(Command::Undo).unwrap_err().error,
            Error::MutationRefused(CoreMutationRefusal::ManualPermitRequired)
        ),
        "REBIND_INVALIDATES_EVERY_OLD_PERMIT"
    );
    replacement.request(Command::Undo).unwrap();
    live.store(false, Ordering::Release);
    assert!(
        matches!(
            replacement.request(Command::Redo).unwrap_err().error,
            Error::MutationRefused(CoreMutationRefusal::ManualPermitRequired)
        ),
        "REVOKED_SOURCE_CANNOT_ACCEPT_ANOTHER_EDIT"
    );
    assert_eq!(
        replacement.pending().unwrap().len(),
        1,
        "REVOKED_SOURCE_RETAINS_RECOVERABLE_WORK"
    );
    assert!(!locked(&core));
}
#[test]
fn snapshot_install_revokes_the_old_stream_before_a_fresh_manual_lease() {
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let core = Core::spawn(&pool, Role::Ordinary, origin, document()).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let permit = attachment
        .manual_permit(
            &Proof,
            None,
            producer_lease(&core, core.creation_branch().unwrap(), 1),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    assert!(permit.is_current().unwrap());
    let cut = attachment.freeze(&Proof).unwrap();
    attachment
        .install_snapshot(
            &Proof,
            cut,
            core.export_history().unwrap().validate().unwrap(),
        )
        .unwrap();
    assert!(!permit.is_current().unwrap(), "INSTALL_REVOKES_OLD_STREAM");
    let cut = attachment.capture(&Proof).unwrap();
    let fresh = attachment
        .manual_permit(
            &Proof,
            Some(cut),
            producer_lease(&core, core.creation_branch().unwrap(), 2),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    assert!(fresh.is_current().unwrap());
    assert!(matches!(
        permit.request(Command::Do(lock(true))),
        Err(Refusal {
            error: Error::MutationRefused(CoreMutationRefusal::ManualPermitRequired),
            ..
        })
    ));
    assert!(matches!(
        fresh.request(Command::Do(lock(true))).unwrap(),
        Event::DocumentChanged { .. }
    ));
    let pending = fresh.pending().unwrap();
    assert_eq!(
        pending[0].decode().unwrap().accepted,
        kinewright_core::undo::CommandKey {
            epoch: core.change_id().unwrap().position.epoch,
            position: 0,
        },
        "NEW_STREAM_ACCEPTS_THE_INSTALLED_EPOCHS_FIRST_KEY"
    );
}

#[test]
fn manual_actor_records_only_normalised_successes_and_explicit_close() {
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let core = Core::spawn(&pool, Role::Ordinary, origin.clone(), document()).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let permit = attachment
        .manual_permit(
            &Proof,
            None,
            producer_lease(&core, origin.branch, 1),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    let before = core.change_id().unwrap();
    assert!(matches!(
        permit
            .request(Command::DoIfRevision {
                expected: TimelineRevision(17),
                operation: lock(true),
                token: None
            })
            .unwrap(),
        Event::RevisionConflict { .. }
    ));
    assert!(matches!(
        permit
            .request(Command::Do(Operation::RemoveTrack {
                track: TrackId(404)
            }))
            .unwrap(),
        Event::OpRejected { .. }
    ));
    assert_eq!(
        core.change_id().unwrap(),
        before,
        "REFUSED_PRODUCER_EDITS_ADVANCE_NO_COUNTER"
    );
    assert!(
        permit.pending().unwrap().is_empty(),
        "REFUSED_PRODUCER_EDITS_ENTER_NO_OUTBOX"
    );
    permit
        .request(Command::DoIfRevision {
            expected: TimelineRevision(0),
            operation: lock(true),
            token: Some(CommandToken(55)),
        })
        .unwrap();
    permit.close_gesture().unwrap();
    let pending = permit.pending().unwrap();
    assert_eq!(pending.len(), 2);
    assert!(
        matches!(
            pending[0].decode().unwrap().action,
            crate::operation_protocol::Action::Do { .. }
        ),
        "ACCEPTED_CONDITIONAL_IS_RECORDED_AS_PLAIN_DO"
    );
    assert!(
        matches!(
            pending[1].decode().unwrap().action,
            crate::operation_protocol::Action::Close
        ),
        "GESTURE_CLOSE_IS_AN_EXPLICIT_ORDERED_MESSAGE"
    );
    assert_eq!(pending[1].decode().unwrap().accepted.position, 1);
}

#[test]
fn manual_warm_edit_and_full_outbox_keep_the_actor_atomic() {
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let core = Core::spawn(&pool, Role::Ordinary, origin.clone(), document()).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let permit = attachment
        .manual_permit(
            &Proof,
            None,
            producer_lease(&core, origin.branch, 1),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    let before = core.counters().unwrap();
    permit.request(Command::Do(lock(true))).unwrap();
    let after = core.counters().unwrap();
    let kernel = after.0.since(before.0);
    let owner = after.1.since(before.1);
    assert_eq!(
        kernel.document_copies, 1,
        "PERMITTED_WARM_EDIT_COPIES_ONE_DOCUMENT"
    );
    assert_eq!(
        kernel.exact_measurements, 0,
        "PERMITTED_WARM_EDIT_MEASURES_NO_DOCUMENT"
    );
    assert_eq!(
        owner.owner_identity_hashes + owner.document_scans + owner.seed_map_copies,
        0,
        "PERMITTED_WARM_EDIT_HAS_NO_OWNER_WHOLE_STATE_WORK"
    );
    for index in 1..crate::operation_protocol::PENDING_COMMANDS {
        permit
            .request(Command::Do(lock(index.is_multiple_of(2))))
            .unwrap();
    }
    let cut = core.change_id().unwrap();
    let token = Some(CommandToken(29));
    assert_eq!(
        permit
            .request(Command::DoIfRevision {
                expected: cut.revision,
                operation: lock(false),
                token
            })
            .unwrap_err(),
        Refusal {
            error: Error::Protocol(crate::operation_protocol::Conflict::Backpressure),
            token,
        },
        "OUTBOX_CAPACITY_REFUSAL_RETAINS_CORRELATION_TOKEN"
    );
    assert!(
        matches!(
            permit.request(Command::DoBatch(vec![])).unwrap(),
            Event::BatchRejected {
                error: kinewright_core::BatchError::Empty,
                ..
            }
        ),
        "EMPTY_BATCH_PRECEDES_FULL_OUTBOX"
    );
    assert_eq!(
        core.change_id().unwrap(),
        cut,
        "FULL_OUTBOX_REFUSAL_CHANGES_NO_ACTOR_STATE"
    );
    assert_eq!(
        permit.pending().unwrap().len(),
        crate::operation_protocol::PENDING_COMMANDS
    );
}

fn model_import(parts: Option<Vec<String>>, cameras: Option<Vec<String>>) -> Command {
    let asset = kinewright_core::ModelAsset {
        id: kinewright_core::ModelAssetId(1),
        title: "Triangle".into(),
        source_path: String::new(),
        sha256: "b".repeat(64),
        byte_len: 100,
        triangles: 1,
        animation: None,
        ignored_extensions: Vec::new(),
        parts,
        cameras,
    };
    Command::Do(Operation::AddModelAsset { asset })
}

fn model_camera_shutter_batch() -> Command {
    use kinewright_core::{
        ClipId, Effect, EffectId, MODEL_SHUTTER_EFFECT, ModelAsset, ModelAssetId, ModelCamera,
        ModelShutterLook, TimeCode,
    };

    let key = "Dolly#123456789abcdef0123456789abcdef0";
    Command::DoBatch(vec![
        Operation::AddTrack {
            track: Track {
                name: None,
                id: TrackId(2),
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![],
            },
        },
        Operation::AddModelAsset {
            asset: ModelAsset {
                id: ModelAssetId(1),
                title: "Rig".into(),
                source_path: String::new(),
                sha256: "b".repeat(64),
                byte_len: 120,
                triangles: 2,
                animation: None,
                ignored_extensions: Vec::new(),
                parts: None,
                cameras: Some(vec![key.into()]),
            },
        },
        Operation::AddModelClip {
            model_asset: ModelAssetId(1),
            track: TrackId(2),
            timeline_start: TimeCode(0),
            duration: TimeCode(30),
            effects: vec![],
        },
        Operation::SetModelCamera {
            clip: ClipId(1),
            camera: Some(ModelCamera::File { key: key.into() }),
        },
        Operation::AddEffect {
            clip: ClipId(1),
            effect: Effect {
                id: EffectId(2),
                name: MODEL_SHUTTER_EFFECT.into(),
                parameters: ModelShutterLook {
                    shutter_degrees: 180,
                }
                .parameters(),
                keyframes: std::collections::BTreeMap::new(),
                enabled: true,
                enabled_curve: None,
            },
        },
    ])
}

fn assert_studio_refuses_model_imports(permit: &ManualPermit) {
    for (parts, cameras) in [
        (None, None),
        (
            Some(vec!["Display#abcdabcdabcdabcdabcdabcdabcdabcd".into()]),
            None,
        ),
        (
            Some(vec!["Display#abcdabcdabcdabcdabcdabcdabcdabcd".into()]),
            Some(vec!["Dolly#123456789abcdef0123456789abcdef0".into()]),
        ),
    ] {
        assert_eq!(
            permit
                .request(model_import(parts, cameras))
                .unwrap_err()
                .error,
            Error::History(HistoryError::StudioModelsUnsupported)
        );
    }
    assert_eq!(
        permit
            .request(model_camera_shutter_batch())
            .unwrap_err()
            .error,
        Error::History(HistoryError::StudioModelsUnsupported)
    );
}

fn assert_studio_refuses_blender_scene_imports(permit: &ManualPermit) {
    let scene = kinewright_core::BlenderScene {
        id: kinewright_core::BlenderSceneId(7),
        sha256: "c".repeat(64),
        byte_len: 512,
        title: "Kitchen".into(),
        source_path: "/offline/kitchen.blend".into(),
    };
    let add = Operation::SetBlenderScene {
        scene: scene.clone(),
        previous_sha256: None,
    };
    let batch = Command::DoBatch(vec![
        Operation::AddTrack {
            track: Track {
                name: None,
                id: TrackId(2),
                kind: TrackKind::Video,
                sync_lock: true,
                clips: vec![],
            },
        },
        add.clone(),
    ]);
    for command in [Command::Do(add), batch] {
        assert_eq!(
            permit.request(command).unwrap_err().error,
            Error::History(HistoryError::StudioBlenderScenesUnsupported)
        );
    }
    let unknown_update = Operation::SetBlenderScene {
        previous_sha256: Some(scene.sha256.clone()),
        scene,
    };
    assert!(matches!(
        permit.request(Command::Do(unknown_update)).unwrap(),
        Event::OpRejected {
            error: kinewright_core::OpError::UnknownBlenderScene(_),
            ..
        }
    ));
}

#[test]
fn manual_input_admission_is_atomic_after_kernel_validation_and_keeps_external_locators() {
    use kinewright_core::{
        AssetId, MediaAsset, MediaKind, MediaSourceFingerprint, Rational, TimeCode,
    };
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let core = Core::spawn(&pool, Role::Ordinary, origin.clone(), document()).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let permit = attachment
        .manual_permit(
            &Proof,
            None,
            producer_lease(&core, origin.branch, 1),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    let owned = || MediaAsset {
        remote_locator: None,
        id: AssetId(2),
        path: "external.mp4".into(),
        name: "test".into(),
        duration: TimeCode(24),
        fps: Rational::new(24, 1).unwrap(),
        kind: MediaKind::Video,
        resolution: Some((1920, 1080)),
        source_fingerprint: MediaSourceFingerprint {
            content_sha256: Some("a".repeat(64)),
            byte_len: Some(100),
        },
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    let before = core.change_id().unwrap();
    let before_identity = core.export_history().unwrap().identity().unwrap();
    assert_studio_refuses_model_imports(&permit);
    assert_studio_refuses_blender_scene_imports(&permit);
    assert_eq!(
        permit
            .request(Command::Do(Operation::AddAsset { asset: owned() }))
            .unwrap_err()
            .error,
        Error::MutationRefused(CoreMutationRefusal::ManualInputRequired),
        "UNCERTIFIED_OWNED_PAYLOAD_IS_REFUSED_BEFORE_ACCEPTANCE"
    );
    assert_eq!(
        core.change_id().unwrap(),
        before,
        "INPUT_REFUSAL_PRESERVES_COMMAND_AND_REVISION_COUNTERS"
    );
    assert_eq!(
        core.export_history().unwrap().identity().unwrap(),
        before_identity,
        "INPUT_REFUSAL_PRESERVES_COMPLETE_HISTORY_AND_OWNER"
    );
    assert!(
        permit.pending().unwrap().is_empty(),
        "INPUT_REFUSAL_PRESERVES_THE_OUTBOX"
    );
    let mut invalid = owned();
    invalid.source_fingerprint.content_sha256 = Some("not-a-digest".into());
    assert!(
        matches!(
            permit
                .request(Command::Do(Operation::AddAsset { asset: invalid }))
                .unwrap(),
            Event::OpRejected { .. }
        ),
        "KERNEL_REFUSAL_PRECEDES_SOURCE_INPUT_ADMISSION"
    );
    let mut external = owned();
    external.source_fingerprint = MediaSourceFingerprint::default();
    assert!(
        matches!(
            permit
                .request(Command::Do(Operation::AddAsset { asset: external }))
                .unwrap(),
            Event::DocumentChanged { .. }
        ),
        "UNHASHED_MEDIA_REMAINS_AN_EXTERNAL_LOCATOR"
    );
    let accepted = permit.pending().unwrap().remove(0).decode().unwrap();
    assert!(
        accepted.context.inputs.is_empty(),
        "EXTERNAL_LOCATOR_NEVER_CLAIMS_OWNED_INPUT_CONTEXT"
    );
}

#[test]
fn an_install_requires_draining_the_original_outbox_and_rebinding_its_new_epoch() {
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let core = Core::spawn(&pool, Role::Ordinary, origin.clone(), document()).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let permit = attachment
        .manual_permit(
            &Proof,
            None,
            producer_lease(&core, origin.branch.clone(), 1),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    permit.request(Command::Do(lock(true))).unwrap();
    let cut = attachment.freeze(&Proof).unwrap();
    let selected = core.export_history().unwrap().validate().unwrap();
    assert_eq!(
        attachment.install_snapshot(&Proof, cut, selected),
        Err(Error::Protocol(
            crate::operation_protocol::Conflict::Backpressure
        )),
        "INSTALL_CANNOT_ABANDON_AN_UNACKNOWLEDGED_ORIGINAL"
    );
    assert_eq!(core.change_id().unwrap(), cut.change());
    assert_eq!(permit.pending().unwrap().len(), 1);
    attachment
        .acknowledge_manual(&Proof, &permit, pending_receipts(&permit))
        .unwrap();
    let selected = core.export_history().unwrap().validate().unwrap();
    attachment.install_snapshot(&Proof, cut, selected).unwrap();
    let installed = attachment.freeze(&Proof).unwrap();
    attachment.resume(&Proof, installed).unwrap();
    assert!(
        core.request(Command::Undo).is_err() && permit.request(Command::Undo).is_err(),
        "INSTALL_CANNOT_RESUME_THE_PREVIOUS_EPOCH_STREAM_OR_A_RAW_PRODUCER"
    );
    let installed = attachment.freeze(&Proof).unwrap();
    let replacement = attachment
        .manual_permit(
            &Proof,
            Some(installed),
            producer_lease(&core, origin.branch, 2),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    replacement.request(Command::Undo).unwrap();
    let message = replacement.pending().unwrap().remove(0).decode().unwrap();
    assert_eq!(
        message.sequence, 1,
        "INSTALL_RESTARTS_THE_ACCEPTED_COMMAND_SEQUENCE"
    );
    assert_eq!(
        message.accepted.epoch, 1,
        "INSTALL_RESTARTS_THE_CORE_ACCEPTANCE_EPOCH"
    );
    assert!(!locked(&core));
}

#[cfg(target_os = "linux")]
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one store admission, permitted edit and cold-open ownership sequence"
)]
fn a_store_admitted_payload_survives_the_permitted_actor_and_cold_record_open() {
    use crate::{
        bundle_copy::SessionStore,
        bundle_records::RecordKind,
        operation_history::{Resource, StoredOwnerRecord},
        operation_inputs::ManualInputs,
        owned_inputs::{OwnedInputEntry, OwnedInputManifest},
        storage_budget::StorageLimits,
    };
    use kinewright_core::{LutAsset, LutAssetId, LutAssetKind, LutAssetSource};
    let temp = kinewright_media::test_support::TempDirectory::new_in(
        &kinewright_media::test_support::workspace_target_dir(),
        "hx-admitted-source-input",
    );
    let mut session = SessionStore::create(temp.root(), StorageLimits::default()).unwrap();
    let bytes = b"owned LUT bytes";
    let resource = ObjectRef {
        sha256: kinewright_media::sha256_bytes(bytes),
        byte_length: bytes.len() as u64,
        record_kind: RecordKind::OwnedLut,
    };
    let _blob = session
        .store_mut()
        .admit_blob(&mut bytes.as_slice(), &resource, &[])
        .unwrap();
    let manifest = OwnedInputManifest {
        project_id: None,
        session_id: Some(session.session_id().clone()),
        owner_epoch: session.store().owner_epoch(),
        entries: vec![OwnedInputEntry {
            entry_id: "lut:1".into(),
            object: resource.clone(),
            dependencies: vec![],
            selected_stream: None,
            time_base: None,
            origin: None,
            profile: None,
        }],
    };
    let context = session.admit_inputs(&manifest).unwrap();
    let certificate = ManualInputs::read(session.store(), &context.reference).unwrap();
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let core = Core::spawn(&pool, Role::Ordinary, origin.clone(), document()).unwrap();
    let attachment = core.attach(&Proof).unwrap();
    let mut lease = producer_lease(&core, origin.branch, 1);
    lease.inputs = context.reference.clone();
    let permit = attachment
        .manual_permit(
            &Proof,
            None,
            lease,
            certificate,
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    let asset = LutAsset {
        id: LutAssetId(1),
        sha256: resource.sha256.clone(),
        title: "owned LUT".into(),
        kind: LutAssetKind::Cube3d,
        size: 2,
        byte_len: resource.byte_length,
        domain_min_millionths: [0; 3],
        authored_space: kinewright_core::WorkingSpace::Sdr709,
        domain_max_millionths: [1_000_000; 3],
        source: LutAssetSource::Imported {
            source_path: "owned.cube".into(),
        },
    };
    assert!(
        matches!(
            permit
                .request(Command::Do(Operation::AddLutAsset { asset }))
                .unwrap(),
            Event::DocumentChanged { .. }
        ),
        "CERTIFIED_PAYLOAD_IS_ACCEPTED_THROUGH_THE_ACTOR_PERMIT"
    );
    permit.request(Command::Undo).unwrap();
    let capture = core.export_history().unwrap();
    let identity = capture.identity().unwrap();
    let record = capture
        .persist(session.store_mut(), |r| {
            Ok(matches!(r, Resource::Lut { .. }).then(|| context.reference.clone()))
        })
        .unwrap();
    drop(capture);
    let reopened = StoredOwnerRecord::read(
        session.store(),
        &record.reference,
        &HistoryPool::new(PoolLimits::default()),
        Role::Ordinary,
    )
    .unwrap()
    .open()
    .unwrap();
    assert_eq!(
        reopened.identity().unwrap(),
        identity,
        "ADMITTED_SOURCE_OWNER_IDENTITY_SURVIVES_COLD_OPEN"
    );
    assert_eq!(
        reopened.history().redo().len(),
        1,
        "ADMITTED_REDO_PAYLOAD_SURVIVES_COLD_OPEN"
    );
    let closure = session
        .store()
        .closure(std::slice::from_ref(&record.reference))
        .unwrap();
    assert!(
        closure.contains(&resource) && closure.contains(&context.reference),
        "ADMITTED_REDO_PAYLOAD_RETAINS_ITS_MANIFEST_AND_BYTES"
    );
}

#[test]
fn a_peer_actor_adopts_the_selected_epoch_at_its_own_frozen_cut() {
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let source = Core::spawn(&pool, Role::Task, origin.clone(), document()).unwrap();
    source.request(Command::Do(lock(true))).unwrap();
    let before = source.change_id().unwrap();
    let peer = Core::open(
        source.export_history().unwrap().validate().unwrap(),
        origin.branch,
        before.revision,
    )
    .unwrap();
    assert_eq!(
        peer.change_id().unwrap().revision,
        before.revision,
        "COLD_ACTOR_OPENS_AT_ITS_SAVED_REVISION"
    );
    let source_attachment = source.attach(&Proof).unwrap();
    let source_cut = source_attachment.freeze(&Proof).unwrap();
    source_attachment
        .install_snapshot(
            &Proof,
            source_cut,
            source.export_history().unwrap().validate().unwrap(),
        )
        .unwrap();
    let selected_epoch = source.change_id().unwrap().position.epoch;
    let peer_attachment = peer.attach(&Proof).unwrap();
    let peer_cut = peer_attachment.freeze(&Proof).unwrap();
    peer_attachment
        .install_snapshot_at_epoch(
            &Proof,
            peer_cut,
            source.export_history().unwrap().validate().unwrap(),
            selected_epoch,
        )
        .unwrap();
    let source_identity = source.export_history().unwrap().identity().unwrap();
    let peer_identity = peer.export_history().unwrap().identity().unwrap();
    assert_eq!(
        peer_identity, source_identity,
        "ACTOR_FORWARDING_USES_THE_SAME_COMBINED_SNAPSHOT_IDENTITY"
    );
    assert_eq!(
        peer.change_id().unwrap().position,
        source.change_id().unwrap().position,
        "ACTOR_FORWARDING_STARTS_EXACTLY_ONE_SHARED_EPOCH"
    );
    assert_eq!(
        peer.change_id().unwrap().revision,
        source.change_id().unwrap().revision,
        "ACTOR_FORWARDING_PRESERVES_REPLICA_REVISION_AGREEMENT"
    );
    assert_eq!(
        peer_attachment.resume(&Proof, peer_cut),
        Err(Error::CaptureChanged),
        "PEER_INSTALL_INVALIDATES_ITS_OLD_FROZEN_CUT"
    );
}

#[test]
fn captured_state_pairs_its_revision_and_position_with_the_same_immutable_record() {
    let pool = HistoryPool::new(PoolLimits::default());
    let core = small(&pool, Role::Ordinary);
    let barrier = Arc::new(std::sync::Barrier::new(2));
    let writer = core.clone();
    let writer_barrier = Arc::clone(&barrier);
    let worker = std::thread::spawn(move || {
        for index in 0..64 {
            writer_barrier.wait();
            assert!(matches!(
                writer.request(Command::Do(lock(index % 2 == 0))).unwrap(),
                Event::DocumentChanged { .. }
            ));
            writer_barrier.wait();
        }
    });
    for round in 0..64 {
        barrier.wait();
        let captured = core.capture_state().unwrap();
        let record = captured.snapshot.history();
        assert_eq!(
            captured.change.position.position, record.position,
            "CAPTURE_IDENTIFIER_NAMES_ITS_EXACT_IMMUTABLE_RECORD"
        );
        assert_eq!(captured.change.position.epoch, record.epoch);
        assert_eq!(
            captured.change.revision.0, record.position,
            "CAPTURE_REVISION_AND_RECORD_HAVE_ONE_ACTOR_CUT"
        );
        assert!((round..=round + 1).contains(&record.position));
        assert_eq!(
            record.document.tracks[0].sync_lock,
            record.position % 2 == 1,
            "CAPTURE_DOCUMENT_MATCHES_ITS_ACCEPTED_POSITION"
        );
        barrier.wait();
    }
    worker.join().unwrap();
    assert_eq!(core.change_id().unwrap().position.position, 64);
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one approved command and Undo lifecycle through discard and retirement"
)]
fn audit_answers_read_command_fate_without_holding_a_task_history() {
    use crate::{
        bundle_records::RecordKind,
        operation_history::{ApprovalAnswer, Direction, RemovedTarget},
    };
    let pool = HistoryPool::new(PoolLimits::default());
    let origin = origin();
    let core = Core::spawn(&pool, Role::Task, origin.clone(), document()).unwrap();
    let do_ref = ObjectRef {
        sha256: "a".repeat(64),
        byte_length: 1,
        record_kind: RecordKind::OwnedEvidence,
    };
    let undo_ref = ObjectRef {
        sha256: "b".repeat(64),
        byte_length: 1,
        record_kind: RecordKind::OwnedEvidence,
    };
    let context = |approval, transition| CommandContext {
        creation: origin.clone(),
        inputs: vec![],
        approval,
        transition,
    };
    core.request_with_context(
        Command::Do(Operation::RemoveTrack { track: TrackId(1) }),
        context(
            Some(Approval {
                reference: do_ref.clone(),
                targets: vec![RemovedTarget::Track(TrackId(1))],
            }),
            None,
        ),
    )
    .unwrap();
    assert_eq!(
        core.approval_answer(do_ref.clone()).unwrap(),
        Some(ApprovalAnswer::Kept)
    );
    let target = core
        .export_history()
        .unwrap()
        .history()
        .undo
        .back()
        .unwrap()
        .evidence()
        .unwrap();
    core.request_with_context(
        Command::Undo,
        context(
            None,
            Some(TransitionApproval {
                id: undo_ref.clone(),
                direction: Direction::Undo,
                target,
            }),
        ),
    )
    .unwrap();
    assert_eq!(
        core.approval_answer(do_ref.clone()).unwrap(),
        Some(ApprovalAnswer::Missing)
    );
    assert_eq!(
        core.approval_answer(undo_ref.clone()).unwrap(),
        Some(ApprovalAnswer::Kept)
    );
    core.request(Command::Redo).unwrap();
    assert_eq!(
        core.approval_answer(do_ref.clone()).unwrap(),
        Some(ApprovalAnswer::Kept)
    );
    assert_eq!(
        core.approval_answer(undo_ref.clone()).unwrap(),
        Some(ApprovalAnswer::Missing)
    );
    core.request(Command::Undo).unwrap();
    core.request(Command::Do(Operation::RemoveTrack { track: TrackId(1) }))
        .unwrap();
    let before = core.counters().unwrap();
    let accounting = pool.usage(Role::Task).unwrap();
    assert_eq!(
        core.approval_answer(do_ref).unwrap(),
        Some(ApprovalAnswer::Missing),
        "AUDIT_QUERY_NEVER_CREDITS_A_DIFFERENT_REMOVAL"
    );
    let held_answer = core.approval_answer(undo_ref).unwrap();
    assert_eq!(
        held_answer,
        Some(ApprovalAnswer::Kept),
        "APPROVED_UNDO_HOLDS_AFTER_ITS_REDO_TARGET_IS_DROPPED"
    );
    assert_eq!(
        pool.usage(Role::Task).unwrap(),
        accounting,
        "AUDIT_QUERY_RETAINS_NO_INDEPENDENT_HISTORY_LEASE"
    );
    let after = core.counters().unwrap();
    let kernel = after.0.since(before.0);
    let owner = after.1.since(before.1);
    assert_eq!(
        (
            kernel.document_copies,
            kernel.exact_measurements,
            owner.owner_identity_hashes,
            owner.document_scans,
            owner.seed_map_copies
        ),
        (0, 0, 0, 0, 0),
        "AUDIT_QUERY_COPIES_AND_HASHES_NO_DOCUMENT_OR_OWNER"
    );
    let attachment = core.attach(&Proof).unwrap();
    let cut = attachment.freeze(&Proof).unwrap();
    attachment.retire(&Proof, cut).unwrap();
    assert_eq!(held_answer, Some(ApprovalAnswer::Kept));
    assert_eq!(
        pool.usage(Role::Task).unwrap(),
        (0, 0),
        "FIXED_AUDIT_ANSWER_DOES_NOT_DELAY_TASK_RELEASE"
    );
}

#[test]
fn delta_fork_preserves_the_current_occurrences_without_a_parent_capture() {
    let pool = HistoryPool::new(PoolLimits::default());
    let mut cases: serde_json::Value = serde_json::from_str(include_str!(
        "../../kinewright-core/tests/support/history_operation_cases.json"
    ))
    .unwrap();
    let document: Document = serde_json::from_value(cases["SplitClip"]["document"].take()).unwrap();
    let operation: Operation =
        serde_json::from_value(cases["SplitClip"]["operation"].take()).unwrap();
    let parent = Core::spawn(&pool, Role::Ordinary, origin(), document).unwrap();
    parent.request(Command::Do(operation)).unwrap();
    let boundary = parent.boundary(1).unwrap();
    let expected = serde_json::to_value(boundary.lineage()).unwrap();
    let expected_document = serde_json::to_value(boundary.document()).unwrap();
    // Leave the existing command applied and an unrelated accepted Close in
    // the parent's counter. Neither parent's history nor counter is inherited.
    parent.close_gesture().unwrap();
    let before = parent.change_id().unwrap();
    let child_origin = origin();
    let child_branch = child_origin.branch.clone();
    let (child, revision) = parent.fork(Role::Task, child_origin, false).unwrap();
    assert_eq!(
        revision, before.revision,
        "FORK_OBSERVES_ONE_PARENT_REVISION"
    );
    assert_eq!(
        parent.change_id().unwrap(),
        before,
        "FORK_LEAVES_PARENT_STATE_UNCHANGED"
    );
    assert_eq!(
        pool.lease_counts(Role::Ordinary).unwrap(),
        (2, 2),
        "FORK_DOES_NOT_TAKE_AN_EXTRA_ORDINARY_CAPTURE"
    );
    drop(boundary);
    let snapshot = child.export_history().unwrap();
    assert_eq!(
        serde_json::to_value(snapshot.seeds()).unwrap(),
        expected,
        "DELTA_FORK_PRESERVES_PARENT_OCCURRENCE_IDENTITIES"
    );
    assert_eq!(
        serde_json::to_value(&snapshot.history().document).unwrap(),
        expected_document,
        "DELTA_FORK_BASELINE_IS_CURRENT_PARENT_DOCUMENT"
    );
    assert!(
        snapshot.history().undo.is_empty() && snapshot.history().redo.is_empty(),
        "DELTA_FORK_STARTS_WITH_EMPTY_STACKS"
    );
    assert_eq!(
        snapshot.history().epoch,
        before.position.epoch + 1,
        "ACTOR_FORK_ADVANCES_THE_PARENT_CAPTURE_EPOCH"
    );
    assert_eq!(child.change_id().unwrap().revision, TimelineRevision(0));
    drop(snapshot);
    let track = match child.request(Command::Query(Query::Document)).unwrap() {
        Event::QueryResult(QueryResult::Document(document)) => document.tracks[0].id,
        _ => unreachable!(),
    };
    child
        .request(Command::Do(Operation::SetTrackSyncLock {
            track,
            locked: true,
        }))
        .unwrap();
    assert_eq!(
        child.export_history().unwrap().origins()[0].creation.branch,
        child_branch,
        "FORK_COMMANDS_BELONG_TO_THE_CHILD_BRANCH"
    );
}

#[test]
fn attachment_capture_is_a_fixed_cut_and_shares_the_actor_identity_domain() {
    let pool = HistoryPool::new(PoolLimits::default());
    let parent = Core::spawn(&pool, Role::Ordinary, origin(), document()).unwrap();
    let replacement = Core::for_test(document()).unwrap();
    assert_ne!(
        parent.actor_identity(),
        replacement.actor_identity(),
        "ACTOR_IDENTITIES_CANNOT_COLLIDE"
    );
    let owner = parent.attach(&Proof).unwrap();
    let cut = owner.capture(&Proof).unwrap();
    assert_eq!(cut.change(), parent.change_id().unwrap());
    assert_eq!(parent.attachment_state().unwrap(), AttachmentState::Live);
    assert_eq!(
        pool.lease_counts(Role::Ordinary).unwrap(),
        (1, 1),
        "ATTACHMENT_CAPTURE_RETAINS_NO_HISTORY_LEASE"
    );
    let frozen = owner.freeze(&Proof).unwrap();
    assert_eq!(cut, frozen);
    assert_eq!(parent.attachment_state().unwrap(), AttachmentState::Frozen);
    owner.resume(&Proof, frozen).unwrap();
}

#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one native publication sequence checks the writer and installing peer at every action"
)]
fn native_publications_are_identical_to_the_peers_selected_install() {
    use crate::operation_history::{ApprovalAnswer, RemovedTarget};
    use crate::operation_protocol::Action;
    let pool = HistoryPool::new(PoolLimits::default());
    let source = origin();
    let writer = Core::spawn(&pool, Role::Task, source.clone(), document()).unwrap();
    let peer = Core::open(
        writer.export_history().unwrap().validate().unwrap(),
        source.branch,
        TimelineRevision(0),
    )
    .unwrap();
    let writer_owner = writer.attach(&Proof).unwrap();
    let peer_owner = peer.attach(&Proof).unwrap();
    let reference = ObjectRef {
        sha256: "a".repeat(64),
        byte_length: 1,
        record_kind: crate::bundle_records::RecordKind::OwnedEvidence,
    };
    let actions = [
        Action::Do {
            operations: vec![Operation::RemoveTrack { track: TrackId(1) }],
            gesture: None,
        },
        Action::Undo,
        Action::Redo,
        Action::Close,
        Action::Undo,
        Action::Undo,
        Action::Redo,
    ];
    for (index, action) in actions.into_iter().enumerate() {
        let cut = writer_owner.freeze(&Proof).unwrap();
        let peer_cut = peer_owner.freeze(&Proof).unwrap();
        assert_eq!(cut.identity(), peer_cut.identity());
        let mut ctx = context();
        if index == 0 {
            ctx.approval = Some(Approval {
                reference: reference.clone(),
                targets: vec![RemovedTarget::Track(TrackId(1))],
            });
        }
        let update = writer_owner
            .prepare_install(&Proof, cut, action, ctx)
            .unwrap();
        let expected = update.identity().unwrap();
        let revision = update.revision();
        assert_eq!(
            revision.0,
            cut.change().revision.0 + 1,
            "NATIVE_INSTALL_ADVANCES_REVISION_EVEN_FOR_CLOSE_OR_EMPTY_UNDO"
        );
        assert_eq!(
            writer_owner.freeze(&Proof).unwrap(),
            cut,
            "NATIVE_PUBLICATION_LEAVES_LIVE_STATE_UNCHANGED_BEFORE_COMMIT"
        );
        let committed = writer_owner.commit_prepared(&Proof, cut, update).unwrap();
        let selected = writer.export_history().unwrap();
        assert_eq!(selected.identity().unwrap(), expected);
        assert_eq!(
            selected.history().epoch,
            cut.change().position.epoch + 1,
            "NATIVE_PUBLICATION_SELECTS_ONE_NEW_INSTALL_EPOCH"
        );
        assert_eq!(
            selected
                .history()
                .undo
                .front()
                .or_else(|| selected.history().redo.first())
                .unwrap()
                .commands()[0]
                .id
                .epoch,
            0,
            "NATIVE_INSTALL_NEVER_REKEYS_THE_APPROVED_COMMAND"
        );
        if index == 0 {
            assert_eq!(
                selected
                    .ledger()
                    .get_approval(&reference)
                    .unwrap()
                    .install_epoch,
                Some(committed.position.epoch),
                "NEW_APPROVAL_HAS_THE_SELECTED_INSTALL_PROVENANCE"
            );
        }
        peer_owner
            .install_snapshot_at_epoch(
                &Proof,
                peer_cut,
                selected.validate().unwrap(),
                committed.position.epoch,
            )
            .unwrap();
        assert_eq!(
            peer_owner.freeze(&Proof).unwrap().identity(),
            expected,
            "NATIVE_PREPARED_IDENTITY_EQUALS_THE_PEERS_INSTALLED_IDENTITY"
        );
        assert_eq!(
            peer.change_id().unwrap().revision,
            revision,
            "NATIVE_PUBLICATION_AND_PEER_INSTALL_SHARE_THE_SAVED_REVISION"
        );
        assert_eq!(
            peer.approval_answer(reference.clone()).unwrap(),
            writer.approval_answer(reference.clone()).unwrap(),
            "NATIVE_PUBLICATION_AND_PEER_INSTALL_SHARE_APPROVAL_FATES"
        );
        if index == 2 {
            assert_eq!(
                peer.approval_answer(reference.clone()).unwrap(),
                Some(ApprovalAnswer::Kept)
            );
        }
    }
}

#[test]
fn the_bound_owner_can_reacquire_a_frozen_attachment_without_thawing_it() {
    struct Other;
    let pool = HistoryPool::new(PoolLimits::default());
    let core = small(&pool, Role::Ordinary);
    core.request(Command::Do(lock(true))).unwrap();
    let owner = core.attach(&Proof).unwrap();
    let cut = owner.freeze(&Proof).unwrap();
    drop(owner);
    let owner = core
        .attach(&Proof)
        .expect("FROZEN_PUBLICATION_REACQUIRES_THE_SAME_OWNER");
    assert!(
        core.attach(&Other).is_err(),
        "FROZEN_PUBLICATION_NEVER_TRANSFERS_AUTHORITY"
    );
    assert_eq!(
        core.attachment_state().unwrap(),
        AttachmentState::Frozen,
        "REACQUIRING_AN_OWNER_DOES_NOT_RESUME_EDITING"
    );
    let same = owner
        .freeze_published(
            &Proof,
            cut.identity(),
            cut.change().position,
            cut.change().revision,
        )
        .unwrap();
    assert_eq!(
        same, cut,
        "PUBLISHED_SHADOW_CUT_HAS_THE_SAME_COMBINED_IDENTITY"
    );
    owner.resume(&Proof, same).unwrap();
    assert!(locked(&core));
}

#[test]
fn last_actor_handle_releases_its_lease_before_the_next_admission() {
    let pool = HistoryPool::new(PoolLimits::default());
    for _ in 0..64 {
        let core = small(&pool, Role::Ordinary);
        let other_handle = core.clone();
        drop(core);
        assert_eq!(
            pool.lease_counts(Role::Ordinary).unwrap().0,
            1,
            "CLONED_HANDLE_KEEPS_ACTOR_LEASE"
        );
        let reader = other_handle.operations(false).unwrap();
        drop(other_handle);
        assert_eq!(
            pool.lease_counts(Role::Ordinary).unwrap().0,
            1,
            "ESCAPED_READER_KEEPS_ITS_OWNED_LEASE"
        );
        drop(reader);
        assert_eq!(
            pool.lease_counts(Role::Ordinary).unwrap().0,
            0,
            "LAST_ACTOR_DROP_RELEASES_BEFORE_RETURN"
        );
    }
}

#[test]
fn two_live_projects_compare_complete_snapshots_with_one_capture_window() {
    let pool = HistoryPool::new(PoolLimits::default());
    let first = small(&pool, Role::Ordinary);
    let second = small(&pool, Role::Ordinary);
    let before = serde_json::to_vec(&second.export_history().unwrap()).unwrap();
    assert_eq!(
        pool.lease_counts(Role::Ordinary).unwrap().0,
        2,
        "SERIALIZED_TEST_EXPECTATION_RELEASES_CAPTURE_WINDOW"
    );
    let after = serde_json::to_vec(&second.export_history().unwrap()).unwrap();
    assert_eq!(
        after, before,
        "SEQUENTIAL_CAPTURES_COMPARE_COMPLETE_OWNER_STATE"
    );
    drop((first, second));
    assert_eq!(
        pool.lease_counts(Role::Ordinary).unwrap().0,
        0,
        "ALL_PROJECT_LEASES_RELEASE_SYNCHRONOUSLY"
    );
    assert!(
        pool.lease_counts(Role::Ordinary).unwrap().1 <= 3,
        "TWO_LIVE_PROJECTS_USE_ONLY_ONE_CAPTURE_WINDOW"
    );
}

#[test]
fn attachment_fences_every_mutator_when_frozen_or_sealed() {
    struct OtherProof;
    let pool = HistoryPool::new(PoolLimits::default());
    let core = small(&pool, Role::Ordinary);
    core.request(Command::Do(lock(true))).unwrap();
    core.request(Command::Undo).unwrap();
    let owner = core.attach(&Proof).unwrap();
    assert!(
        matches!(
            core.attach(&OtherProof),
            Err(Error::MutationRefused(CoreMutationRefusal::OwnerRequired))
        ),
        "FIRST_ATTACHMENT_IDENTITY_CANNOT_BE_REBOUND"
    );
    let cut = owner.freeze(&Proof).unwrap();
    let before = serde_json::to_value(core.export_history().unwrap()).unwrap();
    let change = core.change_id().unwrap();
    for refusal in [CoreMutationRefusal::Frozen, CoreMutationRefusal::Sealed] {
        for command in [
            Command::Do(lock(false)),
            Command::DoBatch(vec![lock(false)]),
            Command::Undo,
            Command::Redo,
        ] {
            assert!(
                matches!(core.request(command), Err(Refusal { error: Error::MutationRefused(actual), .. }) if actual == refusal),
                "FROZEN_AND_SEALED_ACTORS_REFUSE_EVERY_RAW_COMMAND: {refusal:?}"
            );
        }
        assert!(
            matches!(core.close_gesture(), Err(Error::MutationRefused(actual)) if actual == refusal),
            "FROZEN_AND_SEALED_ACTORS_REFUSE_RAW_CLOSE: {refusal:?}"
        );
        let incoming = core.export_history().unwrap().validate().unwrap();
        assert!(
            matches!(
                core.install_snapshot(incoming),
                Err(Error::MutationRefused(CoreMutationRefusal::OwnerRequired))
            ),
            "RAW_INSTALL_CANNOT_BYPASS_THE_BOUND_ATTACHMENT"
        );
        assert_eq!(
            core.change_id().unwrap(),
            change,
            "FENCED_COMMANDS_PRESERVE_THE_ACCEPTED_CUT"
        );
        assert_eq!(
            serde_json::to_value(core.export_history().unwrap()).unwrap(),
            before,
            "FENCED_COMMANDS_PRESERVE_THE_COMPLETE_OWNER"
        );
        if refusal == CoreMutationRefusal::Frozen {
            owner.seal(&Proof, cut).unwrap();
        }
    }
    assert!(
        matches!(
            owner.capture(&Proof),
            Err(Error::MutationRefused(CoreMutationRefusal::Sealed))
        ),
        "SEALED_ATTACHMENT_CANNOT_ISSUE_A_FRESH_CUT"
    );
    assert!(
        matches!(
            owner.freeze(&Proof),
            Err(Error::MutationRefused(CoreMutationRefusal::Sealed))
        ),
        "SEALED_ATTACHMENT_CANNOT_FREEZE_AGAIN"
    );
    assert!(
        matches!(
            owner.resume(&Proof, cut),
            Err(Error::MutationRefused(CoreMutationRefusal::Sealed))
        ),
        "SEALED_ATTACHMENT_CANNOT_RESUME_AN_OLD_CUT"
    );
    let incoming = core.export_history().unwrap().validate().unwrap();
    assert!(
        matches!(
            owner.install_snapshot(&Proof, cut, incoming),
            Err(Error::MutationRefused(CoreMutationRefusal::Sealed))
        ),
        "SEALED_ATTACHMENT_CANNOT_INSTALL_ANOTHER_SNAPSHOT"
    );
    assert_eq!(core.change_id().unwrap(), change);
    assert_eq!(
        serde_json::to_value(core.export_history().unwrap()).unwrap(),
        before
    );
}

#[test]
fn prepared_shadow_follows_gui_folds_at_each_command_boundary() {
    // These are independent process participants with the same semantic origin.
    let gui_pool = HistoryPool::new(PoolLimits::default());
    let writer_pool = HistoryPool::new(PoolLimits::default());
    let source = origin();
    let make = |pool: &HistoryPool| {
        let owner = OwnerHistory::measured(
            pool,
            Role::Ordinary,
            Role::Ordinary.policy(),
            &source,
            RoleBounds {
                step_cap: 1,
                ..Role::Ordinary.bounds()
            },
            || Ok(document()),
        )
        .unwrap();
        Core::spawn_owner(owner, source.branch.clone(), TimelineRevision::default()).unwrap()
    };
    let gui = make(&gui_pool);
    let writer = make(&writer_pool);
    let gui_owner = gui.attach(&Proof).unwrap();
    let writer_owner = writer.attach(&Proof).unwrap();
    let permit = gui_owner
        .manual_permit(
            &Proof,
            None,
            producer_lease(&gui, source.branch.clone(), 1),
            crate::operation_inputs::ManualInputs::fixture(),
            Arc::new(AtomicBool::new(true)),
        )
        .unwrap();
    for (index, command) in [
        Command::Do(lock(true)),
        Command::Do(lock(false)),
        Command::Undo,
        Command::Redo,
    ]
    .into_iter()
    .enumerate()
    {
        permit.request(command).unwrap();
        let message = permit.pending().unwrap().last().unwrap().decode().unwrap();
        let cut = writer_owner.freeze(&Proof).unwrap();
        let update = writer_owner.prepare(&Proof, cut, message.action, message.context);
        assert!(
            update.is_ok(),
            "SHADOW_REPLAYS_GUI_FOLD_AT_THE_SAME_COMMAND_BOUNDARY: {:?}",
            update.as_ref().err()
        );
        writer_owner
            .commit_prepared(&Proof, cut, update.unwrap())
            .unwrap();
        let installed = writer_owner.freeze(&Proof).unwrap();
        writer_owner.resume(&Proof, installed).unwrap();
        let left = gui.export_history().unwrap();
        let right = writer.export_history().unwrap();
        assert_eq!(
            left.identity().unwrap(),
            right.identity().unwrap(),
            "GUI_AND_SHADOW_FOLD_IDENTITIES_AGREE"
        );
        assert_eq!(
            serde_json::to_value(&left).unwrap(),
            serde_json::to_value(&right).unwrap(),
            "GUI_AND_SHADOW_COMPLETE_OWNER_STATES_AGREE"
        );
        if index == 1 {
            assert_eq!(left.history().undo.len(), 1);
            assert!(
                left.fold_frontier().is_some(),
                "THE_TEST_ACTUALLY_FOLDED_A_STEP"
            );
        }
    }
}

/// An undo or a redo says which edit it went through, whole gestures included,
/// and one that finds nothing to do names none.
#[test]
fn an_undo_and_a_redo_name_the_edit_they_went_through() {
    let core = Core::for_test(document()).unwrap();
    let send = |command| match core.request(command).unwrap() {
        Event::DocumentChanged { replayed, .. } => replayed.map(|edit| edit.to_vec()),
        other => panic!("{other:?}"),
    };
    let gesture = |value| Command::DoBatchCoalesced {
        operations: vec![lock(value)],
        coalesce_key: "drag".into(),
    };
    let batch = vec![lock(true), lock(false), lock(true)];
    assert_eq!(send(Command::Undo), None);
    assert_eq!(send(Command::DoBatch(batch.clone())), None);
    assert_eq!(send(gesture(true)), None);
    assert_eq!(send(gesture(false)), None);
    let dragged = Some(vec![lock(true), lock(false)]);
    assert_eq!(send(Command::Undo), dragged);
    assert_eq!(send(Command::Undo), Some(batch.clone()));
    assert_eq!(send(Command::Undo), None, "nothing is left to undo");
    assert_eq!(send(Command::Redo), Some(batch));
    assert_eq!(send(Command::Redo), dragged);
    assert_eq!(send(Command::Redo), None, "nothing is left to redo");
    send(Command::Undo);
    send(Command::Do(lock(true)));
    assert_eq!(
        send(Command::Redo),
        None,
        "a new edit drops what was undone"
    );
    assert_eq!(send(Command::Undo), Some(vec![lock(true)]));
}

fn nested_phone() -> (
    Core,
    TimelineRevision,
    kinewright_core::ClipId,
    kinewright_core::ModelScreen,
) {
    use kinewright_core::{CompositeId, ModelAsset, ModelAssetId, ModelScreen, TimeCode};

    let part = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
    let asset = ModelAsset {
        id: ModelAssetId(1),
        title: "Phone".into(),
        source_path: "phone.glb".into(),
        sha256: "c".repeat(64),
        byte_len: 120,
        triangles: 2,
        animation: None,
        ignored_extensions: Vec::new(),
        parts: Some(vec![part.into()]),
        cameras: None,
    };
    let screen = ModelScreen {
        part: part.into(),
        shot: CompositeId(1),
    };
    let core = Core::for_test(document()).unwrap();
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoBatch(vec![
            Operation::AddModelAsset { asset },
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Screen".into(),
            },
            Operation::AddComposite {
                composite: CompositeId(2),
                name: "Stage".into(),
            },
            Operation::AddTrack {
                track: Track {
                    id: TrackId(90),
                    name: None,
                    kind: TrackKind::Video,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }
            .inside(CompositeId(2)),
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track: TrackId(90),
                timeline_start: TimeCode(0),
                duration: TimeCode(45),
                effects: Vec::new(),
            }
            .inside(CompositeId(2)),
        ]))
        .unwrap()
    else {
        panic!("setup batch rejected");
    };
    let clip = doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0].id;
    (core, revision, clip, screen)
}

#[test]
fn actor_runs_scoped_model_screen_edits_with_revision_guards_and_undo_replay() {
    use kinewright_core::{
        BatchError, ClipContent, CompositeId, ModelAssetId, ModelClip, ModelScreen, OpError,
    };

    let (core, revision, clip, screen) = nested_phone();
    let scoped = Operation::SetModelScreen {
        clip,
        screen: Some(screen.clone()),
    }
    .inside(CompositeId(2));

    assert!(matches!(
        core.request(Command::DoIfRevision {
            expected: TimelineRevision(revision.0 + 1),
            operation: scoped.clone(),
            token: None,
        })
        .unwrap(),
        Event::RevisionConflict { .. }
    ));

    let Event::DocumentChanged { revision, .. } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: scoped.clone(),
            token: None,
        })
        .unwrap()
    else {
        panic!("scoped SetModelScreen rejected");
    };
    let Event::QueryResult(QueryResult::Clip(Some(found))) =
        core.request(Command::Query(Query::Clip(clip))).unwrap()
    else {
        panic!("nested model clip query");
    };
    assert_eq!(
        found.content,
        ClipContent::Model(ModelClip::Screen {
            asset: ModelAssetId(1),
            screen: Box::new(screen.clone()),
        })
    );

    let bad_batch = vec![
        Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked: true,
        },
        Operation::SetModelScreen {
            clip,
            screen: Some(ModelScreen {
                part: "Wrong#abcdabcdabcdabcdabcdabcdabcdabcd".into(),
                shot: CompositeId(1),
            }),
        }
        .inside(CompositeId(2)),
    ];
    assert!(matches!(
        core.request(Command::DoBatchIfRevision {
            expected: revision,
            operations: bad_batch,
        })
        .unwrap(),
        Event::BatchRejected {
            error: BatchError::OperationFailed {
                error: OpError::ModelPartMissing { clip: failed, .. },
                ..
            },
            ..
        } if failed == clip
    ));
    assert!(!locked(&core));
    assert_eq!(core.change_id().unwrap().revision, revision);

    let wire = serde_json::to_vec(&core.portable_history().unwrap()).unwrap();
    let portable: PortableHistory = serde_json::from_slice(&wire).unwrap();
    let peer = Core::peer_for_test(portable).unwrap();
    let Event::DocumentChanged { doc, replayed, .. } = peer.request(Command::Undo).unwrap() else {
        panic!("peer undo");
    };
    assert_eq!(replayed.as_deref(), Some(std::slice::from_ref(&scoped)));
    assert_eq!(
        doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0].content,
        ClipContent::Model(ModelAssetId(1).into())
    );
    let Event::DocumentChanged { doc, replayed, .. } = peer.request(Command::Redo).unwrap() else {
        panic!("peer redo");
    };
    assert_eq!(replayed.as_deref(), Some(std::slice::from_ref(&scoped)));
    assert_eq!(
        doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0]
            .content
            .model_screen(),
        Some(&screen)
    );
}

fn nested_camera_rig() -> (
    Core,
    TimelineRevision,
    kinewright_core::ClipId,
    kinewright_core::ModelScreen,
    kinewright_core::ModelCamera,
) {
    use kinewright_core::{
        CompositeId, ModelAsset, ModelAssetId, ModelCamera, ModelScreen, TimeCode,
    };

    let part = "Display#abcdabcdabcdabcdabcdabcdabcdabcd";
    let key = "Dolly#123456789abcdef0123456789abcdef0";
    let asset = ModelAsset {
        id: ModelAssetId(1),
        title: "Rig".into(),
        source_path: "rig.glb".into(),
        sha256: "e".repeat(64),
        byte_len: 152,
        triangles: 2,
        animation: Some("Move".into()),
        ignored_extensions: Vec::new(),
        parts: Some(vec![part.into()]),
        cameras: Some(vec![key.into()]),
    };
    let screen = ModelScreen {
        part: part.into(),
        shot: CompositeId(1),
    };
    let camera = ModelCamera::File { key: key.into() };
    let core = Core::for_test(document()).unwrap();
    let Event::DocumentChanged { doc, revision, .. } = core
        .request(Command::DoBatch(vec![
            Operation::AddModelAsset { asset },
            Operation::AddComposite {
                composite: CompositeId(1),
                name: "Screen".into(),
            },
            Operation::AddComposite {
                composite: CompositeId(2),
                name: "Stage".into(),
            },
            Operation::AddTrack {
                track: Track {
                    id: TrackId(90),
                    name: None,
                    kind: TrackKind::Video,
                    sync_lock: true,
                    clips: Vec::new(),
                },
            }
            .inside(CompositeId(2)),
            Operation::AddModelClip {
                model_asset: ModelAssetId(1),
                track: TrackId(90),
                timeline_start: TimeCode(0),
                duration: TimeCode(45),
                effects: Vec::new(),
            }
            .inside(CompositeId(2)),
        ]))
        .unwrap()
    else {
        panic!("nested camera setup rejected");
    };
    let clip = doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0].id;
    (core, revision, clip, screen, camera)
}

fn replay_journal_entries(
    baseline: &JournalBaseline,
    journal_sub: &JournalSubscription,
    journal_rx: &crossbeam_channel::Receiver<JournalEntry>,
) -> (usize, Arc<Document>) {
    journal_sub.finish_in_background().unwrap();
    let replay_core = Core::for_test((*baseline.document).clone()).unwrap();
    let mut recorded_commands = 0_usize;
    while let Ok(entry) = journal_rx.recv() {
        match entry {
            JournalEntry::Command(record) => {
                let parsed: JournalCommand = serde_json::from_slice(&record.bytes).unwrap();
                record.persisted();
                recorded_commands += 1;
                let cmd = match parsed {
                    JournalCommand::Do(op) => Command::Do(op),
                    JournalCommand::DoBatch(ops) => Command::DoBatch(ops),
                    JournalCommand::DoBatchCoalesced {
                        operations,
                        coalesce_key,
                    } => Command::DoBatchCoalesced {
                        operations,
                        coalesce_key,
                    },
                    JournalCommand::Undo => Command::Undo,
                    JournalCommand::Redo => Command::Redo,
                };
                assert!(matches!(
                    replay_core.request(cmd).unwrap(),
                    Event::DocumentChanged { .. }
                ));
            }
            JournalEntry::Fence(reply) => {
                let _ = reply.send(());
            }
            JournalEntry::End => break,
        }
    }
    let Event::QueryResult(QueryResult::Document(replayed_doc)) = replay_core
        .request(Command::Query(Query::Document))
        .unwrap()
    else {
        panic!("replayed document query");
    };
    (recorded_commands, replayed_doc)
}

fn assert_portable_camera_undo_redo(
    core: &Core,
    scoped_batch: &[Operation],
    switch_to_matched: &Operation,
    expected: (
        &kinewright_core::ModelCamera,
        &kinewright_core::ModelCamera,
        &kinewright_core::ModelScreen,
    ),
) {
    use kinewright_core::{ClipContent, CompositeId, ModelAssetId, ModelClip, ModelShutterLook};

    let (file_camera, matched, screen) = expected;
    let wire = serde_json::to_vec(&core.portable_history().unwrap()).unwrap();
    let portable: PortableHistory = serde_json::from_slice(&wire).unwrap();
    let peer = Core::peer_for_test(portable).unwrap();
    let Event::DocumentChanged { doc, replayed, .. } = peer.request(Command::Undo).unwrap() else {
        panic!("peer undo matched switch");
    };
    assert_eq!(
        replayed.as_deref(),
        Some(std::slice::from_ref(switch_to_matched))
    );
    let nested = &doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0];
    assert_eq!(
        nested.content,
        ClipContent::Model(ModelClip::Camera {
            asset: ModelAssetId(1),
            camera: Box::new(file_camera.clone()),
            screen: Some(Box::new(screen.clone())),
        })
    );
    assert_eq!(
        ModelShutterLook::of(&nested.effects),
        Some(ModelShutterLook {
            shutter_degrees: 180
        })
    );
    let Event::DocumentChanged { doc, replayed, .. } = peer.request(Command::Undo).unwrap() else {
        panic!("peer undo initial camera + shutter batch");
    };
    assert_eq!(replayed.as_deref(), Some(scoped_batch));
    assert_eq!(
        doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0].content,
        ClipContent::Model(ModelAssetId(1).into())
    );
    let Event::DocumentChanged { replayed, .. } = peer.request(Command::Redo).unwrap() else {
        panic!("peer redo batch");
    };
    assert_eq!(replayed.as_deref(), Some(scoped_batch));
    let Event::DocumentChanged { doc, replayed, .. } = peer.request(Command::Redo).unwrap() else {
        panic!("peer redo matched switch");
    };
    assert_eq!(
        replayed.as_deref(),
        Some(std::slice::from_ref(switch_to_matched))
    );
    assert_eq!(
        doc.composite(CompositeId(2)).unwrap().tracks[0].clips[0].content,
        ClipContent::Model(ModelClip::Camera {
            asset: ModelAssetId(1),
            camera: Box::new(matched.clone()),
            screen: Some(Box::new(screen.clone())),
        })
    );
}

fn scoped_camera_shutter_batch(
    clip: kinewright_core::ClipId,
    screen: &kinewright_core::ModelScreen,
    file_camera: &kinewright_core::ModelCamera,
) -> Vec<Operation> {
    use kinewright_core::{
        CompositeId, Effect, EffectId, Keyframe, KeyframeInterpolation, MODEL_SHUTTER_EFFECT,
        ModelShutterLook, TimeCode,
    };

    vec![
        Operation::SetModelScreen {
            clip,
            screen: Some(screen.clone()),
        }
        .inside(CompositeId(2)),
        Operation::SetModelCamera {
            clip,
            camera: Some(file_camera.clone()),
        }
        .inside(CompositeId(2)),
        Operation::AddEffect {
            clip,
            effect: Effect {
                id: EffectId(2),
                name: MODEL_SHUTTER_EFFECT.into(),
                parameters: ModelShutterLook {
                    shutter_degrees: 180,
                }
                .parameters(),
                keyframes: std::collections::BTreeMap::new(),
                enabled: true,
                enabled_curve: None,
            },
        }
        .inside(CompositeId(2)),
        Operation::UpsertEffectKeyframe {
            clip,
            effect: EffectId(2),
            name: "shutter_degrees".into(),
            key: Keyframe {
                at: TimeCode(12),
                value: 270,
                interpolation: KeyframeInterpolation::Linear,
                tangent_in: 0,
                tangent_out: 0,
            },
        }
        .inside(CompositeId(2)),
    ]
}

#[test]
fn actor_runs_scoped_model_camera_and_shutter_with_journal_and_portable_replay() {
    use kinewright_core::{BatchError, CompositeId, MatchedCamera, ModelCamera, OpError};

    let (core, revision, clip, screen, file_camera) = nested_camera_rig();
    let (baseline, journal_sub, journal_rx) =
        core.subscribe_journal(Duration::from_secs(5)).unwrap();

    let scoped_batch = scoped_camera_shutter_batch(clip, &screen, &file_camera);
    let Event::DocumentChanged { revision, .. } = core
        .request(Command::DoBatchIfRevision {
            expected: revision,
            operations: scoped_batch.clone(),
        })
        .unwrap()
    else {
        panic!("scoped camera + screen + shutter batch rejected");
    };

    let matched = ModelCamera::Matched(MatchedCamera {
        lens_um: 35_000,
        tilt_mdeg: -5_000,
        yaw_mdeg: -1_500,
        roll_mdeg: 100,
        center_x_ppm: 500_000,
        center_y_ppm: 500_000,
    });
    let switch_to_matched = Operation::SetModelCamera {
        clip,
        camera: Some(matched.clone()),
    }
    .inside(CompositeId(2));
    assert!(matches!(
        core.request(Command::DoIfRevision {
            expected: TimelineRevision(revision.0 + 1),
            operation: switch_to_matched.clone(),
            token: None,
        })
        .unwrap(),
        Event::RevisionConflict { .. }
    ));
    let Event::DocumentChanged {
        doc: live_doc,
        revision,
        ..
    } = core
        .request(Command::DoIfRevision {
            expected: revision,
            operation: switch_to_matched.clone(),
            token: None,
        })
        .unwrap()
    else {
        panic!("scoped switch to matched camera rejected");
    };

    let missing_camera_batch = vec![
        Operation::SetTrackSyncLock {
            track: TrackId(1),
            locked: true,
        },
        Operation::SetModelCamera {
            clip,
            camera: Some(ModelCamera::File {
                key: "Missing#123456789abcdef0123456789abcdef0".into(),
            }),
        }
        .inside(CompositeId(2)),
    ];
    assert!(matches!(
        core.request(Command::DoBatchIfRevision {
            expected: revision,
            operations: missing_camera_batch,
        })
        .unwrap(),
        Event::BatchRejected {
            error: BatchError::OperationFailed {
                error: OpError::ModelCameraMissing { clip: failed, .. },
                ..
            },
            ..
        } if failed == clip
    ));
    assert!(!locked(&core));
    assert_eq!(core.change_id().unwrap().revision, revision);

    let (recorded_commands, replayed_doc) =
        replay_journal_entries(&baseline, &journal_sub, &journal_rx);
    assert_eq!(recorded_commands, 2);
    assert_eq!(replayed_doc, live_doc);
    assert_portable_camera_undo_redo(
        &core,
        &scoped_batch,
        &switch_to_matched,
        (&file_camera, &matched, &screen),
    );
}
