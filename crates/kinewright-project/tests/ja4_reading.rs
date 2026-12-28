//! One explicit reading on an owned recording, through the saved Studio owner.
#![cfg(all(feature = "test-util", target_os = "linux"))]

use kinewright_core::{
    AssetTranscript, ClipId, Command, Document, Event, MediaAsset, Operation, TimeCode, Track,
    TrackId, TrackKind, TranscriptWord,
};
use kinewright_media::test_support::{TempDirectory, wav_f32};
use kinewright_project::{
    bundle::BundleWriteAdmission,
    editing_session::Ja1EditingSession,
    operation_actor::Core,
    operation_history::{HistoryPool, PoolLimits},
    receipts::{CommandId, ReceiptLookup},
    studio_records::MetadataEnvelope,
    take_choice::{ReadingCoverage, RememberReading},
};
use std::path::Path;

fn open(path: &Path) -> Ja1EditingSession {
    Ja1EditingSession::open(path, &HistoryPool::new(PoolLimits::default())).unwrap()
}

fn apply(owner: &Ja1EditingSession, op: Operation) {
    assert!(matches!(
        owner.core().request(Command::Do(op)).unwrap(),
        Event::DocumentChanged { .. }
    ));
}

fn placement(asset: &MediaAsset) -> Operation {
    Operation::AddClip {
        track: TrackId(1),
        asset: asset.id,
        at: TimeCode(0),
        source: TimeCode(16)..TimeCode(40),
    }
}

fn fixture(temp: &TempDirectory) -> (Ja1EditingSession, MediaAsset) {
    let core = Core::for_test(Document {
        tracks: vec![Track {
            name: None,
            id: TrackId(1),
            kind: TrackKind::Audio,
            sync_lock: true,
            clips: vec![],
        }],
        ..Document::default()
    })
    .unwrap();
    let mut owner = Ja1EditingSession::activate(
        &temp.path("edit.kinewright"),
        BundleWriteAdmission::new_document(),
        &core,
        None,
    )
    .unwrap();
    owner.save_active().unwrap();
    let source = temp.path("reading.wav");
    std::fs::write(&source, wav_f32(&vec![0.1; 144_000], 48_000, 1)).unwrap();
    let (asset, _) = owner.import_owned_media(&source).unwrap();
    std::fs::remove_file(source).unwrap();
    apply(&owner, placement(&asset));
    owner.save_active().unwrap();
    (owner, asset)
}

fn request(
    owner: &mut Ja1EditingSession,
    asset: &MediaAsset,
) -> (MetadataEnvelope, RememberReading) {
    let issuer = owner.issue_metadata_issuer_for("local-editor").unwrap();
    let envelope = owner
        .metadata_envelope(CommandId {
            issuer,
            sequence: 1,
        })
        .unwrap();
    let choice = RememberReading {
        expected_root_generation: owner.metadata_generation().unwrap(),
        expected_checkpoint: owner.manual_checkpoint_ref().unwrap(),
        clip: ClipId(1),
        script: "The crowd left.".into(),
        transcript: AssetTranscript {
            asset: asset.id,
            source_fps: asset.fps,
            content_sha256: asset.source_fingerprint.content_sha256.clone().unwrap(),
            words: [
                ("The", 2),
                ("crowd", 5),
                ("left.", 8),
                ("The", 20),
                ("crowd", 23),
                ("left.", 26),
            ]
            .into_iter()
            .map(|(text, start)| TranscriptWord {
                text: text.into(),
                source_start: TimeCode(start),
                source_end: TimeCode(start + 2),
                speaker: None,
            })
            .collect(),
        },
        words: 3..6,
        reason: "Keep the second reading.".into(),
    };
    (envelope, choice)
}

#[test]
fn chosen_words_survive_save_trim_reopen_and_lost_reply() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "remember-reading");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, mut choice) = request(&mut owner, &asset);
    // Recognition rounds starts down and ends up. A boundary between
    // frames appears in both words, including in the unselected take.
    choice.transcript.words[0].source_end = TimeCode(6);
    choice.transcript.words[3].source_end = TimeCode(24);
    assert!(owner.check_reading().unwrap().is_none());
    let before = owner.core().export_history().unwrap();
    let result = owner.remember_reading(&envelope, &choice).unwrap();
    let ReceiptLookup::Committed(receipt) = &result else {
        panic!("missing receipt")
    };
    let (_, saved) = owner.manual_checkpoint().unwrap();
    assert_eq!(saved.head_id, receipt.head_id);
    assert_eq!(saved.predecessor, envelope.expected_head);
    assert_ne!(Some(&saved.head_id), envelope.expected_head.as_ref());
    assert!(!owner.dirty().unwrap());
    assert_eq!(owner.core().export_history().unwrap(), before);
    let original = owner.check_reading().unwrap().unwrap();
    assert_eq!(
        saved.take_map_revision_ref.as_ref(),
        Some(&original.take_map)
    );
    assert_eq!(original.word_frames, TimeCode(20)..TimeCode(28));
    assert_eq!(original.coverage, ReadingCoverage::Covered);
    assert_eq!(*original.choice, choice);
    drop(original);
    apply(
        &owner,
        Operation::TrimClip {
            clip: ClipId(1),
            new_source: TimeCode(16)..TimeCode(27),
        },
    );
    owner.save_active().unwrap();
    drop(owner);
    let path = temp.path("edit.kinewright");
    let mut owner = open(&path);
    let bytes = std::fs::read(&path).unwrap();
    assert_eq!(owner.remember_reading(&envelope, &choice).unwrap(), result);
    let refreshed = owner.metadata_envelope(envelope.id.clone()).unwrap();
    assert_eq!(
        owner.remember_reading(&refreshed, &choice).unwrap(),
        ReceiptLookup::IdPayloadConflict
    );
    let now = owner.check_reading().unwrap().unwrap();
    assert_eq!(*now.choice, choice);
    assert_eq!(now.coverage, ReadingCoverage::WordsCut);
    assert_eq!(std::fs::read(&path).unwrap(), bytes);
}

#[test]
fn replacing_the_same_clip_id_never_transfers_the_choice_even_after_save_as() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-reuse");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, choice) = request(&mut owner, &asset);
    owner.remember_reading(&envelope, &choice).unwrap();
    let original = owner.check_reading().unwrap().unwrap();
    let map = original.take_map.clone();
    let occurrence = original.occurrence.clone();
    drop(original);
    apply(&owner, Operation::DeleteClip { clip: choice.clip });
    owner.save_active().unwrap();
    assert_eq!(
        owner.check_reading().unwrap().unwrap().coverage,
        ReadingCoverage::OccurrenceMissing
    );
    apply(&owner, placement(&asset));
    owner.save_active().unwrap();
    assert!(
        owner
            .core()
            .export_history()
            .unwrap()
            .history()
            .document
            .clip(choice.clip)
            .is_some()
    );
    let copy = temp.path("copy.kinewright");
    assert!(matches!(
        owner
            .save_as(
                &copy,
                kinewright_project::storage_budget::StorageLimits::default()
            )
            .unwrap(),
        kinewright_project::bundle_copy::CopyStatus::Committed(_)
    ));
    drop(owner);
    let mut owner = open(&copy);
    let reused = owner.check_reading().unwrap().unwrap();
    assert_eq!(reused.coverage, ReadingCoverage::OccurrenceMissing);
    assert_eq!(reused.occurrence, occurrence);
    assert_eq!(reused.take_map, map);
    assert_eq!(*reused.choice, choice);
    drop(reused);
    assert!(owner.remember_reading(&envelope, &choice).is_err());
    for command in [Command::Undo, Command::Undo] {
        owner.core().request(command).unwrap();
    }
    owner.save_active().unwrap();
    drop(owner);
    let mut owner = open(&copy);
    assert_eq!(
        owner.check_reading().unwrap().unwrap().coverage,
        ReadingCoverage::Covered
    );
    for command in [Command::Redo, Command::Redo] {
        owner.core().request(command).unwrap();
    }
    owner.save_active().unwrap();
    let redone = owner.check_reading().unwrap().unwrap();
    assert_eq!(redone.coverage, ReadingCoverage::OccurrenceMissing);
    assert_eq!(redone.take_map, map);
}

#[test]
fn invalid_evidence_stale_state_and_unbound_issuers_do_not_consume_the_command() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-refuse");
    let (mut owner, asset) = fixture(&temp);
    let unbound = owner.issue_metadata_issuer().unwrap();
    let (envelope, choice) = request(&mut owner, &asset);
    let foreign = owner
        .metadata_envelope(CommandId {
            issuer: unbound,
            sequence: 1,
        })
        .unwrap();
    let path = temp.path("edit.kinewright");
    let before = std::fs::read(&path).unwrap();
    assert!(owner.remember_reading(&foreign, &choice).is_err());
    let mut stale = envelope.clone();
    stale.owner_epoch = stale.owner_epoch.wrapping_add(1);
    assert!(owner.remember_reading(&stale, &choice).is_err());
    let mut stale = envelope.clone();
    stale.expected_head = None;
    assert!(owner.remember_reading(&stale, &choice).is_err());
    let invalid: &[fn(&mut RememberReading)] = &[
        |request| request.words = 0..3,
        |request| request.words = 4..6,
        |request| request.words = 3..7,
        |request| request.script = "The crowd did not leave.".into(),
        |request| request.script.push_str("\nAnother line."),
        |request| request.transcript.words[4].source_start = TimeCode(18),
        |request| request.transcript.words[3].source_end = TimeCode(25),
        |request| request.transcript.words[0].source_end = TimeCode(7),
        |request| request.transcript.words[0].source_start = TimeCode(-1),
        |request| request.transcript.words[4].text = "cloud".into(),
        |request| request.transcript.content_sha256 = "a".repeat(64),
        |request| request.transcript.source_fps = kinewright_core::Rational::new(1, 1).unwrap(),
        |request| request.expected_root_generation -= 1,
        |request| request.expected_checkpoint.sha256 = "b".repeat(64),
        |request| request.reason = " ".into(),
        |request| request.reason = "a".repeat(257),
        |request| request.script = "a".repeat(65_536),
    ];
    for (index, mutation) in invalid.iter().enumerate() {
        let mut wrong = choice.clone();
        mutation(&mut wrong);
        assert!(
            owner.remember_reading(&envelope, &wrong).is_err(),
            "mutation {index}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert!(owner.check_reading().unwrap().is_none());
    }
    apply(
        &owner,
        Operation::SetClipEnabled {
            clip: choice.clip,
            enabled: false,
        },
    );
    assert!(owner.remember_reading(&envelope, &choice).is_err());
    owner.save_active().unwrap();
    assert!(owner.remember_reading(&envelope, &choice).is_err());
    let (disabled, request_disabled) = request(&mut owner, &asset);
    assert!(
        owner
            .remember_reading(&disabled, &request_disabled)
            .is_err()
    );
    owner.core().request(Command::Undo).unwrap();
    owner.save_active().unwrap();
    let updated = owner.metadata_envelope(envelope.id).unwrap();
    let valid = RememberReading {
        expected_root_generation: owner.metadata_generation().unwrap(),
        expected_checkpoint: owner.manual_checkpoint_ref().unwrap(),
        ..choice
    };
    assert!(matches!(
        owner.remember_reading(&updated, &valid).unwrap(),
        ReceiptLookup::Committed(_)
    ));
    let mut altered = valid.clone();
    altered.reason.push('!');
    assert_eq!(
        owner.remember_reading(&updated, &altered).unwrap(),
        ReceiptLookup::IdPayloadConflict
    );
    let (fresh, second) = request(&mut owner, &asset);
    assert!(owner.remember_reading(&fresh, &second).is_err());
    assert_eq!(*owner.check_reading().unwrap().unwrap().choice, valid);
}

#[test]
fn publication_failure_and_uncertainty_obey_the_metadata_receipt_barrier() {
    use kinewright_project::io_observer::fail_once;
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-reconcile");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, choice) = request(&mut owner, &asset);
    let initial = owner.manual_checkpoint_ref().unwrap();
    assert!(
        fail_once("root_file_sync", || owner
            .remember_reading(&envelope, &choice))
        .is_err()
    );
    assert_eq!(owner.manual_checkpoint_ref().unwrap(), initial);
    assert!(owner.check_reading().unwrap().is_none());
    assert!(
        fail_once("root_rename_io", || owner
            .remember_reading(&envelope, &choice))
        .is_err()
    );
    assert!(owner.has_unresolved_publication());
    owner.reconcile_metadata().unwrap();
    assert_eq!(owner.manual_checkpoint_ref().unwrap(), initial);
    assert!(owner.check_reading().unwrap().is_none());
    assert!(
        fail_once("root_parent_sync", || owner
            .remember_reading(&envelope, &choice))
        .is_err()
    );
    assert!(owner.has_unresolved_publication());
    assert!(owner.check_reading().is_err());
    assert_eq!(
        owner.remember_reading(&envelope, &choice).unwrap(),
        ReceiptLookup::Pending
    );
    owner.reconcile_metadata().unwrap();
    assert!(matches!(
        owner.remember_reading(&envelope, &choice).unwrap(),
        ReceiptLookup::Committed(_)
    ));
    assert_eq!(
        owner.metadata_generation().unwrap(),
        choice.expected_root_generation + 1
    );
    assert_eq!(
        owner.check_reading().unwrap().unwrap().coverage,
        ReadingCoverage::Covered
    );
}

#[test]
fn old_readers_accept_unchosen_bundles_and_block_required_or_damaged_evidence() {
    use kinewright_project::{bundle::LoadedBundle, bundle_recovery::without_api_probe};
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-recovery");
    let (owner, asset) = fixture(&temp);
    drop(owner);
    let path = temp.path("edit.kinewright");
    let load = || LoadedBundle::read(&path, &HistoryPool::new(PoolLimits::default()));
    without_api_probe("take-choice", load).unwrap();
    let mut owner = open(&path);
    let (envelope, choice) = request(&mut owner, &asset);
    owner.remember_reading(&envelope, &choice).unwrap();
    let check = owner.check_reading().unwrap().unwrap();
    let evidence = path
        .with_extension("kinewright-assets")
        .join("studio/objects")
        .join(&check.evidence.sha256);
    drop(check);
    drop(owner);
    assert!(matches!(
        without_api_probe("take-choice", load),
        Err(kinewright_project::bundle::BundleError::Unsupported(_))
    ));
    let mut bytes = std::fs::read(&evidence).unwrap();
    bytes[0] ^= 1;
    std::fs::write(evidence, bytes).unwrap();
    assert!(load().is_err());
}

#[test]
fn a_zero_pending_budget_and_a_live_manual_stream_each_refuse_a_new_choice() {
    use kinewright_project::{bundle::BundleError, storage_budget::StorageLimits};
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-quota");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, choice) = request(&mut owner, &asset);
    let before = std::fs::read(temp.path("edit.kinewright")).unwrap();
    drop(owner);
    let mut loaded = kinewright_project::bundle::LoadedBundle::read_with_limits_probe(
        &temp.path("edit.kinewright"),
        StorageLimits {
            pending_commands: 0,
            ..StorageLimits::default()
        },
        &HistoryPool::new(PoolLimits::default()),
    )
    .unwrap();
    let inputs = loaded.root().unwrap().input_manifest_ref.clone();
    let core = loaded.open_manual().unwrap();
    let mut owner =
        Ja1EditingSession::from_bundle(loaded.into_writer().unwrap(), &core, inputs).unwrap();
    let envelope = owner.metadata_envelope(envelope.id).unwrap();
    assert!(matches!(
        owner.remember_reading(&envelope, &choice),
        Err(BundleError::Capacity(_))
    ));
    assert_eq!(std::fs::read(temp.path("edit.kinewright")).unwrap(), before);
    drop(owner);
    drop(core);
    let mut owner = open(&temp.path("edit.kinewright"));
    owner
        .issue_manual_lease("a".repeat(64), "owned-stream".into())
        .unwrap();
    let (streamed, fresh) = request(&mut owner, &asset);
    assert!(owner.manual_checkpoint().unwrap().1.stream.is_some());
    assert!(owner.remember_reading(&streamed, &fresh).is_err());
    assert!(owner.check_reading().unwrap().is_none());
}

#[test]
fn selecting_a_pre_choice_checkpoint_does_not_invent_a_choice_or_strip_the_original() {
    use kinewright_project::{
        bundle_recovery::RecoverySelection, bundle_switch::ProjectSelectionResult,
    };
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-selection");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, choice) = request(&mut owner, &asset);
    let branch = owner.manual_branch_id().unwrap();
    owner.remember_reading(&envelope, &choice).unwrap();
    let original = owner.check_reading().unwrap().unwrap().take_map;
    let prior = owner.list_recovery_points().unwrap().remove(0);
    owner.prepare_recovery(prior).unwrap();
    assert!(matches!(
        owner.select_local(),
        ProjectSelectionResult::Activated(_)
    ));
    assert!(owner.check_reading().unwrap().is_none());
    owner
        .prepare_recovery(RecoverySelection::WorkingBranch(branch))
        .unwrap();
    assert!(matches!(
        owner.select_local(),
        ProjectSelectionResult::Activated(_)
    ));
    drop(owner);
    let mut loaded = kinewright_project::bundle::LoadedBundle::read(
        &temp.path("edit.kinewright"),
        &HistoryPool::new(PoolLimits::default()),
    )
    .unwrap();
    assert_eq!(
        loaded
            .manual_checkpoint()
            .unwrap()
            .take_map_revision_ref
            .as_ref(),
        Some(&original)
    );
    let core = loaded.open_manual().unwrap();
    let mut bundle = loaded.into_writer().unwrap();
    let parent = bundle.manual_branch_id().clone();
    let child = bundle
        .fork_branch(
            &parent,
            kinewright_project::operation_history::Role::Ordinary,
        )
        .unwrap();
    assert_eq!(
        bundle
            .checkpoint(&child)
            .unwrap()
            .take_map_revision_ref
            .as_ref(),
        Some(&original)
    );
    drop(core);
}

#[test]
fn acknowledged_receipt_compaction_keeps_the_reading_without_reviving_the_issuer() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-retired");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, choice) = request(&mut owner, &asset);
    owner.remember_reading(&envelope, &choice).unwrap();
    drop(owner);
    let path = temp.path("edit.kinewright");
    let mut loaded = kinewright_project::bundle::LoadedBundle::read(
        &path,
        &HistoryPool::new(PoolLimits::default()),
    )
    .unwrap();
    let inputs = loaded.root().unwrap().input_manifest_ref.clone();
    let core = loaded.open_manual().unwrap();
    let mut bundle = loaded.into_writer().unwrap();
    let issuer = &envelope.id.issuer;
    bundle
        .acknowledge_issuer(issuer, envelope.id.sequence, &core, &inputs)
        .unwrap();
    bundle.retire_issuer(issuer, true, &core, &inputs).unwrap();
    drop(bundle);
    drop(core);
    let mut owner = open(&path);
    assert!(owner.remember_reading(&envelope, &choice).is_err());
    let check = owner.check_reading().unwrap().unwrap();
    assert_eq!(*check.choice, choice);
    assert_eq!(check.coverage, ReadingCoverage::Covered);
    drop(check);

    // The receipt is gone. The choice itself must retain its evidence
    // when the directory is moved away and the cut rescued elsewhere.
    let other = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-rescue");
    let copy = other.path("rescued.kinewright");
    apply(
        &owner,
        Operation::TrimClip {
            clip: choice.clip,
            new_source: TimeCode(17)..TimeCode(40),
        },
    );
    assert!(
        kinewright_project::io_observer::fail_once("root_parent_sync", || owner.save_active())
            .is_err()
    );
    std::fs::rename(temp.root(), other.path("removed-drive")).unwrap();
    let offer = owner.probe_active().unwrap().unwrap();
    let capture = owner.prepare_rescue(&offer).unwrap().unwrap();
    let selection = owner
        .preview_rescue(
            capture,
            kinewright_project::storage_budget::StorageLimits::default(),
        )
        .unwrap();
    let consent = selection.consent();
    let destination = owner.inspect_rescue_destination(&copy).unwrap();
    assert!(
        owner
            .rescue(selection, &consent, &destination)
            .unwrap()
            .activated
    );
    drop(owner);
    let recovered = open(&copy);
    let check = recovered.check_reading().unwrap().unwrap();
    assert_eq!(*check.choice, choice);
    assert_eq!(check.coverage, ReadingCoverage::Covered);
    drop((check, recovered));

    // No ledger row remains. A valid standalone map must still belong to
    // this project or to one of the source projects carried by the copy.
    let mut file: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&copy).unwrap()).unwrap();
    assert!(
        !file["studio"]["origin_project_ids"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    file["studio"]["origin_project_ids"] = serde_json::json!([]);
    std::fs::write(&copy, serde_json::to_vec(&file).unwrap()).unwrap();
    assert!(matches!(
        kinewright_project::bundle::LoadedBundle::read(&copy, &HistoryPool::new(PoolLimits::default())),
        Err(kinewright_project::bundle::BundleError::Corrupt(message)) if message == "reading project"
    ));
}

#[test]
fn verification_refuses_changed_owned_bytes_after_an_initial_success() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-source");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, choice) = request(&mut owner, &asset);
    owner.remember_reading(&envelope, &choice).unwrap();
    assert_eq!(
        owner.check_reading().unwrap().unwrap().coverage,
        ReadingCoverage::Covered
    );
    let path = temp
        .path("edit.kinewright-assets/studio/objects")
        .join(&choice.transcript.content_sha256);
    let mut data = std::fs::read(&path).unwrap();
    *data.last_mut().unwrap() ^= 1;
    std::fs::write(path, data).unwrap();
    assert!(owner.check_reading().is_err());
}

#[test]
fn the_same_words_in_a_retimed_split_or_replaced_clip_do_not_prove_coverage() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-placement");
    let (mut owner, asset) = fixture(&temp);
    let replacement = temp.path("alternative.wav");
    std::fs::write(&replacement, wav_f32(&vec![0.2; 144_000], 48_000, 1)).unwrap();
    let (other, _) = owner.import_owned_media(&replacement).unwrap();
    owner.save_active().unwrap();
    let (envelope, choice) = request(&mut owner, &asset);
    owner.remember_reading(&envelope, &choice).unwrap();
    let clip = choice.clip;
    for (edit, coverage) in [
        (
            Operation::SetClipSpeed {
                clip,
                speed_percent: 50,
            },
            ReadingCoverage::UnsupportedPlacement,
        ),
        (
            Operation::SplitClip {
                clip,
                at: TimeCode(14),
            },
            ReadingCoverage::OccurrenceMissing,
        ),
        (
            Operation::ReplaceClip {
                clip,
                asset: other.id,
                source: TimeCode(16)..TimeCode(40),
            },
            ReadingCoverage::SourceChanged,
        ),
    ] {
        apply(&owner, edit);
        owner.save_active().unwrap();
        let checked = owner.check_reading().unwrap().unwrap();
        assert_eq!(checked.coverage, coverage);
        assert_eq!(*checked.choice, choice);
        drop(checked);
        assert!(matches!(
            owner.core().request(Command::Undo).unwrap(),
            Event::DocumentChanged { .. }
        ));
        owner.save_active().unwrap();
        assert_eq!(
            owner.check_reading().unwrap().unwrap().coverage,
            ReadingCoverage::Covered
        );
    }
}

#[test]
fn a_local_editor_cannot_choose_a_reading_after_host_handover() {
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-handover");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, choice) = request(&mut owner, &asset);
    drop(owner);
    let mut owner = open(&temp.path("edit.kinewright"));
    let _handover = owner.prepare_host_attachment().unwrap();
    assert!(matches!(
        owner.remember_reading(&envelope, &choice),
        Err(kinewright_project::bundle::BundleError::Identity(message)) if message.contains("retention")
    ));
}

#[test]
fn both_the_run_candidate_and_its_task_inherit_the_selected_reading() {
    use kinewright_project::{
        bundle_recovery::RecoverySelection, bundle_switch::ProjectSelectionResult,
        editing_session::DurableBranchRole,
    };
    let temp = TempDirectory::new_in(Path::new(env!("CARGO_TARGET_TMPDIR")), "reading-fork");
    let (mut owner, asset) = fixture(&temp);
    let (envelope, choice) = request(&mut owner, &asset);
    owner.remember_reading(&envelope, &choice).unwrap();
    let original = owner.check_reading().unwrap().unwrap().take_map;
    let candidate = owner
        .fork_durable_branch("candidate", DurableBranchRole::RunCandidate)
        .unwrap();
    let binding = owner.candidate_binding(candidate.branch_id()).unwrap();
    let task = owner
        .fork_registered_from_candidate(&binding, "reader")
        .unwrap();
    let branches = [candidate.branch_id().clone(), task.branch_id().clone()];
    drop((candidate, task, owner));
    let mut owner = open(&temp.path("edit.kinewright"));
    for branch in branches {
        owner
            .prepare_recovery(RecoverySelection::WorkingBranch(branch))
            .unwrap();
        assert!(matches!(
            owner.select_local(),
            ProjectSelectionResult::Activated(_)
        ));
        let check = owner
            .check_reading()
            .unwrap()
            .expect("branch lost the reading");
        assert_eq!(check.take_map, original);
        assert_eq!(check.coverage, ReadingCoverage::Covered);
    }
}
