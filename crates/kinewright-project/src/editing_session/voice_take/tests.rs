use super::*;
use crate::{
    bundle::BundleWriteAdmission, media_sandbox::observe_confined_probes, operation_actor::Core,
    owned_inputs::OwnedInputRef,
};
use kinewright_core::{Command, Event, MAIN_TIMELINE, TimeCode, Track, TrackId, TrackKind};
use kinewright_media::{
    test_support::{TempDirectory, workspace_target_dir},
    voice_take::wav,
};
use std::io::Read as _;

fn edit(owner: &Ja1EditingSession, command: Command) {
    let event = owner.core().request(command).unwrap();
    assert!(matches!(event, Event::DocumentChanged { .. }), "{event:?}");
}

fn recording() -> (TempDirectory, Ja1EditingSession, MediaAsset) {
    let dir = TempDirectory::new_in(&workspace_target_dir(), "studio-voice");
    let path = dir.path("sound.kinewright");
    let core = Core::for_test(Document::default()).unwrap();
    let mut owner =
        Ja1EditingSession::activate(&path, BundleWriteAdmission::new_document(), &core, None)
            .unwrap();
    owner.save_active().unwrap();
    let source = dir.path("recording.wav");
    std::fs::write(&source, wav(&vec![0.25; 19_200]).unwrap()).unwrap();
    let (asset, _) = owner.import_owned_media(&source).unwrap();
    std::fs::remove_file(source).unwrap();
    (dir, owner, asset)
}

fn add_audio_track() -> Operation {
    Operation::AddTrack {
        track: Track {
            id: TrackId(1),
            kind: TrackKind::Audio,
            clips: vec![],
            name: None,
            sync_lock: true,
        },
    }
}

fn fixture(timeline: CompositeId) -> (TempDirectory, Ja1EditingSession, VoiceTakeTarget) {
    let (dir, mut owner, asset) = recording();
    if timeline != MAIN_TIMELINE {
        edit(
            &owner,
            Command::Do(Operation::AddComposite {
                composite: timeline,
                name: "Interview".into(),
            }),
        );
    }
    let frames = 101..4902;
    edit(
        &owner,
        Command::DoBatch(vec![
            add_audio_track().inside(timeline),
            Operation::AddSampleAudio {
                track: TrackId(1),
                asset: asset.id,
                at: 3203,
                source: frames.clone(),
                decoded_frames: 9600,
            }
            .inside(timeline),
        ]),
    );
    owner.save_active().unwrap();
    let target = VoiceTakeTarget {
        timeline,
        revision: owner.core().change_id().unwrap().revision,
        clip: ClipId(1),
        source: asset.id,
        frames,
        fingerprint: asset.source_fingerprint,
    };
    (dir, owner, target)
}

fn take() -> Vec<u8> {
    wav(&vec![-0.375; 9602]).unwrap()
}

#[test]
fn nested_take_reopens_and_one_undo_restores_the_whole_cut() {
    let (dir, mut owner, target) = fixture(CompositeId(1));
    let before = owner.current_document().unwrap();
    let bytes = take();
    let (result, probes) = observe_confined_probes(|| owner.apply_voice_take(&target, &bytes));
    result.unwrap();
    assert!(probes > 0);
    assert!(!owner.dirty().unwrap());
    let after = owner.current_document().unwrap();
    assert_eq!(after.media_pool.len(), 2);
    assert_eq!(after.asset(target.source), before.asset(target.source));
    let shot = after.composite_timeline(target.timeline).unwrap();
    let clip = &shot.tracks[0].clips[0];
    assert_eq!(clip.id, target.clip);
    let audio = clip.sample_audio().unwrap();
    assert_eq!(audio.at, 3203);
    assert_eq!(audio.source, 0..4801);
    assert_eq!(audio.decoded_frames, 4801);
    let asset = after.asset(clip.asset).unwrap();
    assert_ne!(asset.id, target.source);
    assert_eq!(asset.kind, kinewright_core::MediaKind::Audio);
    assert_eq!(
        asset.source_fingerprint.content_sha256,
        Some(kinewright_media::sha256_bytes(&bytes))
    );
    let pool = owner.core().history_pool().clone();
    drop(owner);
    let path = dir.path("sound.kinewright");
    let mut reopened = Ja1EditingSession::open(&path, &pool).unwrap();
    assert_eq!(reopened.current_document().unwrap(), after);
    edit(&reopened, Command::Undo);
    assert_eq!(reopened.current_document().unwrap(), before);
    reopened.save_active().unwrap();
    drop(reopened);
    let reopened = Ja1EditingSession::open(&path, &pool).unwrap();
    edit(&reopened, Command::Redo);
    assert_eq!(reopened.current_document().unwrap(), after);
    let inputs = reopened.current_inputs_ref().clone();
    let manifest = reopened
        .store()
        .unwrap()
        .read_input_manifest(&inputs)
        .unwrap();
    let entry = manifest
        .entries
        .iter()
        .find(|e| e.matches_media_asset(asset))
        .unwrap()
        .clone();
    let mut lease = reopened
        .store()
        .unwrap()
        .lease_input(&OwnedInputRef {
            manifest_ref: inputs,
            entry,
        })
        .unwrap();
    let mut actual = vec![];
    lease.read_to_end(&mut actual).unwrap();
    assert_eq!(actual, bytes);
}

#[test]
fn preparation_pins_the_extension_until_the_manual_lease_takes_over() {
    let (_dir, mut owner, target) = fixture(MAIN_TIMELINE);
    let document = owner.current_document().unwrap();
    let inputs = owner.current_inputs_ref().clone();
    let root = owner.root_sha256().unwrap();
    let prepared = owner.prepare_voice_take(&target, &take()).unwrap();
    assert_eq!(owner.current_document().unwrap(), document);
    assert_eq!(owner.current_inputs_ref(), &inputs);
    assert_eq!(owner.root_sha256().unwrap(), root);
    assert_eq!(prepared.manifest.entries.len(), 2);
    let asset = &prepared.asset;
    assert!(asset.path.starts_with("studio/voice"));
    assert!(asset.name.starts_with("Isolated voice"));
    let operations = target.operations(&document, asset).unwrap();
    assert_eq!(
        operations,
        vec![
            Operation::AddAsset {
                asset: asset.clone()
            },
            Operation::EditSampleAudio {
                clip: target.clip,
                edit: AudioEdit::ReplaceTake {
                    asset: asset.id,
                    decoded_frames: 4801
                },
            }
        ]
    );
    owner
        .active_bundle_mut()
        .unwrap()
        .collect_after_ack()
        .unwrap();
    let lease = owner
        .issue_manual_lease_for_inputs("v".repeat(64), "t".repeat(64), &prepared)
        .unwrap();
    assert_eq!(lease.inputs, prepared.inputs_ref);
    drop(prepared);
    owner
        .active_bundle_mut()
        .unwrap()
        .collect_after_ack()
        .unwrap();
    assert_eq!(owner.current_document().unwrap(), document);
    assert_eq!(owner.current_inputs_ref(), &lease.inputs);
    assert_eq!(owner.manual_input_context().unwrap().entries.len(), 2);
}

#[test]
fn malformed_or_mismatched_wavs_never_reach_the_probe() {
    let (_dir, mut owner, target) = fixture(MAIN_TIMELINE);
    let root = owner.root_sha256().unwrap();
    let inputs = owner.current_inputs_ref().clone();
    let before = owner.core().change_id().unwrap();
    let ((), probes) = observe_confined_probes(|| {
        let mut refuse = |bytes: &[u8]| {
            assert!(matches!(
                owner.apply_voice_take(&target, bytes),
                Err(BundleError::Unsupported(_))
            ));
        };
        refuse(&[]);
        refuse(&wav(&vec![0.25; 9600]).unwrap());
        let mut bytes = take();
        for offset in [0, 4, 8, 12, 16, 20, 22, 24, 28, 32, 34, 36, 40] {
            bytes[offset] ^= 1;
            refuse(&bytes);
            bytes[offset] ^= 1;
        }
        bytes.push(0);
        refuse(&bytes);
        bytes.pop();
        for sample in [f32::NAN, f32::INFINITY, 1.01, -1.01] {
            bytes[44..48].copy_from_slice(&sample.to_le_bytes());
            refuse(&bytes);
        }
    });
    assert_eq!(probes, 0);
    assert_eq!(owner.root_sha256().unwrap(), root);
    assert_eq!(owner.current_inputs_ref(), &inputs);
    assert_eq!(owner.core().change_id().unwrap(), before);
}

#[test]
fn target_must_still_name_the_same_cut_in_the_live_saved_document() {
    let (dir, mut owner, target) = fixture(MAIN_TIMELINE);
    let root = owner.root_sha256().unwrap();
    let bytes = take();
    for changed in [
        VoiceTakeTarget {
            revision: TimelineRevision(0),
            ..target.clone()
        },
        VoiceTakeTarget {
            timeline: CompositeId(7),
            ..target.clone()
        },
        VoiceTakeTarget {
            clip: ClipId(7),
            ..target.clone()
        },
        VoiceTakeTarget {
            source: AssetId(7),
            ..target.clone()
        },
        VoiceTakeTarget {
            frames: 102..4903,
            ..target.clone()
        },
        VoiceTakeTarget {
            fingerprint: MediaSourceFingerprint::default(),
            ..target.clone()
        },
    ] {
        assert!(matches!(
            owner.prepare_voice_take(&changed, &bytes),
            Err(BundleError::HistoryChanged)
        ));
    }
    let cut = owner.freeze_manual_barrier().unwrap();
    assert!(owner.apply_voice_take(&target, &bytes).is_err());
    owner.resume_manual_barrier(&cut).unwrap();
    assert_eq!(owner.root_sha256().unwrap(), root);
    let core = Core::for_test(owner.current_document().unwrap()).unwrap();
    let mut unsaved = Ja1EditingSession::new(
        dir.root(),
        &core,
        crate::storage_budget::StorageLimits::default(),
    )
    .unwrap();
    assert!(
        unsaved
            .prepare_voice_take(
                &VoiceTakeTarget {
                    revision: core.change_id().unwrap().revision,
                    ..target
                },
                &bytes
            )
            .is_err()
    );
}

#[test]
fn replaced_owned_recording_aborts_the_take_before_issuer_publication() {
    let (dir, mut owner, target) = fixture(MAIN_TIMELINE);
    let object = dir
        .path("sound.kinewright-assets/studio/objects")
        .join(target.fingerprint.content_sha256.as_ref().unwrap());
    let mut different = std::fs::read(&object).unwrap();
    different[44] ^= 1;
    let root = owner.root_sha256().unwrap();
    let inputs = owner.current_inputs_ref().clone();
    let before = owner.core().change_id().unwrap();
    let result = crate::io_observer::at_barrier(
        "import_chunk_streamed",
        move || {
            std::fs::write(&object, &different).unwrap();
        },
        || owner.apply_voice_take(&target, &take()),
    );
    assert!(result.is_err());
    assert!(owner.prepare_voice_take(&target, &take()).is_err());
    assert_eq!(owner.core().change_id().unwrap(), before);
    assert_eq!(owner.root_sha256().unwrap(), root);
    assert_eq!(owner.current_inputs_ref(), &inputs);
}

#[test]
fn refused_replacement_does_not_publish_an_asset_or_an_issuer() {
    let (_dir, mut owner, mut target) = fixture(MAIN_TIMELINE);
    edit(
        &owner,
        Command::Do(Operation::EditSampleAudio {
            clip: target.clip,
            edit: AudioEdit::SpectralRepair {
                repair: Some(kinewright_core::SpectralCorrection {
                    frames: 180..240,
                    band_hz: 110..250,
                    attenuation_tenth_db: 80,
                    enabled: true,
                }),
            },
        }),
    );
    owner.save_active().unwrap();
    let before = owner.core().change_id().unwrap();
    target.revision = before.revision;
    let inputs = owner.current_inputs_ref().clone();
    let root = owner.root_sha256().unwrap();
    assert!(owner.apply_voice_take(&target, &take()).is_err());
    assert_eq!(owner.core().change_id().unwrap(), before);
    assert_eq!(owner.current_document().unwrap().media_pool.len(), 1);
    assert_eq!(owner.current_inputs_ref(), &inputs);
    assert_eq!(owner.root_sha256().unwrap(), root);
}

#[test]
fn identical_takes_have_distinct_asset_ids_and_share_owned_bytes() {
    let (_dir, mut owner, target) = fixture(MAIN_TIMELINE);
    let bytes = take();
    owner.apply_voice_take(&target, &bytes).unwrap();
    let before = owner.current_document().unwrap();
    let first = before
        .asset(before.clip(target.clip).unwrap().asset)
        .unwrap();
    let next = VoiceTakeTarget {
        revision: owner.core().change_id().unwrap().revision,
        source: first.id,
        fingerprint: first.source_fingerprint.clone(),
        frames: 0..4801,
        ..target
    };
    owner.apply_voice_take(&next, &bytes).unwrap();
    let after = owner.current_document().unwrap();
    let second = after.asset(after.clip(next.clip).unwrap().asset).unwrap();
    assert_ne!(first.id, second.id);
    assert_eq!(first.path, second.path);
    assert_eq!(first.name, second.name);
    let inputs = owner.manual_input_context().unwrap();
    let object = |asset| {
        &inputs
            .entries
            .iter()
            .find(|entry| entry.matches_media_asset(asset))
            .unwrap()
            .object
    };
    assert_eq!(object(first), object(second));
    edit(&owner, Command::Undo);
    assert_eq!(owner.current_document().unwrap(), before);
}

#[test]
fn an_edit_during_import_survives_without_a_partial_take() {
    let (_dir, mut owner, mut target) = fixture(MAIN_TIMELINE);
    let root = owner.root_sha256().unwrap();
    let inputs = owner.current_inputs_ref().clone();
    let core = owner.core().clone();
    let result = crate::io_observer::at_barrier(
        "import_chunk_streamed",
        move || {
            let change = Operation::SetTrackSyncLock {
                track: TrackId(1),
                locked: false,
            };
            assert!(matches!(
                core.request(Command::Do(change)).unwrap(),
                Event::DocumentChanged { .. }
            ));
        },
        || owner.apply_voice_take(&target, &take()),
    );
    assert!(matches!(result, Err(BundleError::HistoryChanged)));
    let edited = owner.current_document().unwrap();
    assert!(!edited.tracks[0].sync_lock);
    assert_eq!(edited.media_pool.len(), 1);
    target.revision = owner.core().change_id().unwrap().revision;
    assert!(owner.apply_voice_take(&target, &take()).is_err());
    assert_eq!(owner.root_sha256().unwrap(), root);
    assert_eq!(owner.current_inputs_ref(), &inputs);
}

#[test]
fn converted_clip_needs_explicit_save_before_apply_and_keeps_both_undo_steps() {
    let (_dir, mut owner, asset) = recording();
    edit(
        &owner,
        Command::DoBatch(vec![
            add_audio_track(),
            Operation::AddClip {
                track: TrackId(1),
                asset: asset.id,
                at: TimeCode::ZERO,
                source: TimeCode::ZERO..asset.duration,
            },
        ]),
    );
    owner.save_active().unwrap();
    let original = owner.current_document().unwrap();
    let clip = original.tracks[0].clips[0].id;
    let root = owner.root_sha256().unwrap();
    let inputs = owner.current_inputs_ref().clone();
    edit(
        &owner,
        Command::Do(Operation::EditSampleAudio {
            clip,
            edit: AudioEdit::Convert {
                decoded_frames: 9600,
            },
        }),
    );
    let converted = owner.current_document().unwrap();
    let audio = converted.clip(clip).unwrap().sample_audio().unwrap();
    let target = VoiceTakeTarget {
        revision: owner.core().change_id().unwrap().revision,
        timeline: MAIN_TIMELINE,
        clip,
        source: asset.id,
        frames: audio.source.clone(),
        fingerprint: asset.source_fingerprint,
    };
    let samples = usize::try_from(target.length().unwrap() * 2).unwrap();
    let bytes = wav(&vec![-0.125; samples]).unwrap();
    let (result, probes) = observe_confined_probes(|| owner.apply_voice_take(&target, &bytes));
    assert!(
        matches!(&result, Err(BundleError::Unsupported(reason)) if reason.contains("Save changes")),
        "{result:?}"
    );
    assert_eq!(probes, 0);
    assert_eq!(owner.current_document().unwrap(), converted);
    assert_eq!(owner.current_inputs_ref(), &inputs);
    assert_eq!(owner.root_sha256().unwrap(), root);
    assert!(owner.dirty().unwrap());
    owner.save_active().unwrap();
    owner.apply_voice_take(&target, &bytes).unwrap();
    let applied = owner.current_document().unwrap();
    assert_ne!(applied.clip(clip).unwrap().asset, asset.id);
    edit(&owner, Command::Undo);
    assert_eq!(owner.current_document().unwrap(), converted);
    edit(&owner, Command::Undo);
    assert_eq!(owner.current_document().unwrap(), original);
    edit(&owner, Command::Redo);
    edit(&owner, Command::Redo);
    assert_eq!(owner.current_document().unwrap(), applied);
}

#[test]
fn closing_a_gesture_moves_the_history_position_without_changing_the_render_revision() {
    let (_dir, mut owner, target) = fixture(MAIN_TIMELINE);
    let before = owner.core().change_id().unwrap();
    owner.core().close_gesture().unwrap();
    let after = owner.core().change_id().unwrap();
    assert_ne!(after.position, before.position);
    assert_eq!(after.revision, target.revision);
    let bytes = take();
    assert!(matches!(
        owner.apply_voice_take(&target, &bytes),
        Err(BundleError::Unsupported(_))
    ));
    owner.save_active().unwrap();
    owner.apply_voice_take(&target, &bytes).unwrap();
}

#[test]
fn full_receipt_ledger_preserves_the_last_issuer_for_a_take_after_retry() {
    use crate::storage_budget::StorageLimits;

    let (dir, owner, target) = fixture(MAIN_TIMELINE);
    let path = dir.path("sound.kinewright");
    let pool = owner.core().history_pool().clone();
    drop(owner);
    let mut owner = Ja1EditingSession::open(&path, &pool).unwrap();
    let before = owner.current_document().unwrap();
    let change = owner.core().change_id().unwrap();
    let inputs = owner.current_inputs_ref().clone();
    let root = std::fs::read(&path).unwrap();
    let issuers = owner.active_bundle().unwrap().issuers.clone();
    assert_eq!(issuers.len(), 1);
    let mut limits = StorageLimits {
        issuers: 2,
        receipts: 1,
        ..StorageLimits::default()
    };
    owner.restrict_manual_limits_probe(limits.clone()).unwrap();
    let bytes = take();
    for _ in 0..3 {
        let result = owner.apply_voice_take(&target, &bytes);
        assert!(
            matches!(
                result,
                Err(BundleError::Capacity("pending command/receipt entries"))
            ),
            "{result:?}"
        );
    }
    assert_eq!(owner.active_bundle().unwrap().issuers, issuers);
    assert_eq!(owner.core().change_id().unwrap(), change);
    assert_eq!(owner.current_inputs_ref(), &inputs);
    assert_eq!(std::fs::read(&path).unwrap(), root);
    assert!(!owner.dirty().unwrap());

    limits.receipts = 2;
    owner.restrict_manual_limits_probe(limits).unwrap();
    owner.apply_voice_take(&target, &bytes).unwrap();
    let after = owner.current_document().unwrap();
    assert_ne!(before, after);
    assert!(!owner.dirty().unwrap());
    drop(owner);
    let reopened = Ja1EditingSession::open(&path, &pool).unwrap();
    assert_eq!(reopened.active_bundle().unwrap().issuers.len(), 2);
    assert_eq!(reopened.current_document().unwrap(), after);
    edit(&reopened, Command::Undo);
    assert_eq!(reopened.current_document().unwrap(), before);
}

#[test]
fn rejected_import_keeps_its_issuer_slot_for_an_ordinary_import() {
    use crate::storage_budget::StorageLimits;

    let dir = TempDirectory::new_in(&workspace_target_dir(), "studio-import-quota");
    let path = dir.path("sound.kinewright");
    let core = Core::for_test(Document::default()).unwrap();
    let mut owner =
        Ja1EditingSession::activate(&path, BundleWriteAdmission::new_document(), &core, None)
            .unwrap();
    owner.save_active().unwrap();
    let source = dir.path("recording.wav");
    std::fs::write(&source, take()).unwrap();
    let root = owner.root_sha256().unwrap();
    let limits = StorageLimits {
        issuers: 1,
        ..StorageLimits::default()
    };
    owner
        .restrict_manual_limits_probe(StorageLimits {
            command_bytes: 1,
            ..limits.clone()
        })
        .unwrap();
    let result = owner.import_owned_media(&source);
    assert!(
        matches!(result, Err(BundleError::Capacity("command bytes"))),
        "{result:?}"
    );
    assert!(owner.active_bundle().unwrap().issuers.is_empty());
    assert_eq!(owner.root_sha256().unwrap(), root);
    owner
        .restrict_manual_limits_probe(StorageLimits {
            pending_commands: 0,
            ..limits.clone()
        })
        .unwrap();
    assert!(matches!(
        owner.import_owned_media(&source),
        Err(BundleError::Capacity("pending command/receipt entries"))
    ));
    owner.restrict_manual_limits_probe(limits).unwrap();
    let refused =
        crate::io_observer::fail_once("root_before_publish", || owner.import_owned_media(&source));
    assert!(refused.is_err());
    assert!(owner.active_bundle().unwrap().issuers.is_empty());
    assert_eq!(owner.root_sha256().unwrap(), root);
    let (asset, report) = owner.import_owned_media(&source).unwrap();
    assert!(report.is_some());
    assert_eq!(
        owner.current_document().unwrap().asset(asset.id),
        Some(&asset)
    );
    assert_eq!(owner.active_bundle().unwrap().issuers.len(), 1);
}

fn assert_saved_media(owner: &Ja1EditingSession) {
    let (_, checkpoint) = owner.manual_checkpoint().unwrap();
    let association = owner.association().unwrap();
    assert!(!owner.dirty().unwrap());
    assert_eq!(association.saved_position(), Some(checkpoint.position));
    assert_eq!(
        association.saved_digest(),
        Some(checkpoint.identity.to_string().as_str())
    );
    assert_eq!(owner.current_inputs_ref(), &checkpoint.input_manifest_ref);
}

#[test]
fn uncertain_take_keeps_the_pending_command_until_the_root_is_reconciled() {
    use crate::receipts::ReceiptLookup;

    for (fault, committed) in [("root_rename_io", false), ("root_parent_sync", true)] {
        let (dir, mut owner, target) = fixture(MAIN_TIMELINE);
        let before = owner.current_document().unwrap();
        let original = owner.active_bundle().unwrap().issuers.clone();
        let inputs = owner.current_inputs_ref().clone();
        let bytes = take();
        let result =
            crate::io_observer::fail_once(fault, || owner.apply_voice_take(&target, &bytes));
        assert!(
            matches!(result, Err(BundleError::DurabilityUnknown)),
            "{result:?}"
        );
        let bundle = owner.active_bundle().unwrap();
        let envelope = bundle.pending_command.as_deref().unwrap().clone();
        assert!(bundle.issuers.contains_key(&envelope.id.issuer));
        assert!(owner.apply_voice_take(&target, &bytes).is_err());
        assert_eq!(owner.current_inputs_ref(), &inputs);
        assert!(owner.reconcile_active().unwrap().is_none());
        assert!(!owner.pending_agent_command());
        if !committed {
            assert_saved_media(&owner);
            assert_eq!(owner.current_inputs_ref(), &inputs);
            assert_eq!(owner.active_bundle().unwrap().issuers, original);
            assert_eq!(owner.current_document().unwrap(), before);
            owner.apply_voice_take(&target, &bytes).unwrap();
        }
        let after = owner.current_document().unwrap();
        assert_eq!(after.media_pool.len(), 2);
        assert_ne!(after.clip(target.clip).unwrap().asset, target.source);
        let samples = owner
            .store()
            .unwrap()
            .manual_playback_inputs(after.clone(), owner.current_inputs_ref())
            .unwrap()
            .test_audio_samples()
            .unwrap();
        assert!(samples.iter().any(|sample| *sample < -0.3));
        assert_saved_media(&owner);
        assert_ne!(owner.current_inputs_ref(), &inputs);
        let change = owner.core().change_id().unwrap();
        assert!(matches!(
            owner.apply_voice_take(&target, &bytes),
            Err(BundleError::HistoryChanged)
        ));
        owner.reconcile_active().unwrap();
        assert_eq!(owner.core().change_id().unwrap(), change);
        assert_saved_media(&owner);
        edit(&owner, Command::Undo);
        assert_eq!(owner.current_document().unwrap(), before);
        assert!(owner.dirty().unwrap());
        let pool = owner.core().history_pool().clone();
        drop(owner);
        let mut reopened = Ja1EditingSession::open(&dir.path("sound.kinewright"), &pool).unwrap();
        assert_eq!(
            reopened.active_bundle().unwrap().issuers.len(),
            original.len() + 1
        );
        assert_eq!(reopened.current_document().unwrap(), after);
        if committed {
            let change = reopened.core().change_id().unwrap();
            let inputs = reopened.current_inputs_ref().clone();
            let core = reopened.core().clone();
            let bundle = reopened.active_bundle_mut().unwrap();
            let lookup = bundle.receipt_lookup(&envelope).unwrap();
            assert!(matches!(lookup, ReceiptLookup::Committed(_)));
            assert_eq!(
                bundle.command(&envelope, &core, &inputs, &[]).unwrap(),
                lookup
            );
            assert_eq!(core.change_id().unwrap(), change);
        }
        edit(&reopened, Command::Undo);
        assert_eq!(reopened.current_document().unwrap(), before);
    }
}

#[test]
fn uncertain_local_import_is_playable_after_a_foreground_probe() {
    let (dir, mut owner, _) = recording();
    let source = dir.path("another.wav");
    std::fs::write(&source, take()).unwrap();
    let before = owner.current_document().unwrap();
    let result =
        crate::io_observer::fail_once("root_parent_sync", || owner.import_owned_media(&source));
    assert!(matches!(result, Err(BundleError::DurabilityUnknown)));
    std::fs::remove_file(source).unwrap();
    let retry = crate::io_observer::fail_once("directory_sync_native", || owner.reconcile_active());
    assert!(retry.is_err());
    assert!(owner.pending_agent_command());
    assert_eq!(owner.current_document().unwrap(), before);
    assert!(owner.probe_active().unwrap().is_none());
    assert!(!owner.pending_agent_command());
    let after = owner.current_document().unwrap();
    assert_eq!(after.media_pool.len(), 2);
    assert_saved_media(&owner);
    owner
        .store()
        .unwrap()
        .manual_playback_inputs(after.clone(), owner.current_inputs_ref())
        .unwrap();

    edit(&owner, Command::Do(add_audio_track()));
    owner.reconcile_active().unwrap();
    assert!(owner.dirty().unwrap());
    edit(&owner, Command::Undo);
    assert_eq!(owner.current_document().unwrap(), after);
    edit(&owner, Command::Undo);
    assert_eq!(owner.current_document().unwrap(), before);
}

#[test]
fn uncertain_import_after_recovering_the_first_save_can_be_saved_again() {
    use crate::{bundle_copy::CopyStatus, storage_budget::StorageLimits};

    let dir = TempDirectory::new_in(&workspace_target_dir(), "studio-import-first-save");
    let path = dir.path("sound.kinewright");
    let core = Core::for_test(Document::default()).unwrap();
    let mut owner = Ja1EditingSession::new(dir.root(), &core, StorageLimits::default()).unwrap();
    let status = crate::io_observer::fail_once("root_parent_sync", || {
        owner.first_save(&path, StorageLimits::default())
    })
    .unwrap();
    assert!(matches!(status, CopyStatus::DurabilityUnknown));
    owner.reconcile_active().unwrap();
    assert_saved_media(&owner);

    let source = dir.path("recording.wav");
    std::fs::write(&source, take()).unwrap();
    let result =
        crate::io_observer::fail_once("root_parent_sync", || owner.import_owned_media(&source));
    assert!(matches!(result, Err(BundleError::DurabilityUnknown)));
    owner.reconcile_active().unwrap();
    assert!(!owner.pending_agent_command());
    assert_saved_media(&owner);
    edit(&owner, Command::Do(add_audio_track()));
    owner.save_active().unwrap();
    let after = owner.current_document().unwrap();
    assert_eq!(after.media_pool.len(), 1);
    drop(owner);
    let reopened = Ja1EditingSession::open(&path, core.history_pool()).unwrap();
    assert_eq!(reopened.current_document().unwrap(), after);
}

#[test]
fn the_live_take_survives_a_failed_receipt_read_only_after_publication() {
    for lookup in [1, 2] {
        let (dir, mut owner, target) = fixture(MAIN_TIMELINE);
        let before = owner.current_document().unwrap();
        let before_issuers = owner.active_bundle().unwrap().issuers.len();
        let bytes = take();
        let result = crate::io_observer::fail_nth("receipt_ledger_read", lookup, || {
            owner.apply_voice_take(&target, &bytes)
        });
        if lookup == 1 {
            assert!(result.is_err());
            assert_eq!(owner.current_document().unwrap(), before);
            assert_saved_media(&owner);
            assert_eq!(owner.active_bundle().unwrap().issuers.len(), before_issuers);
            owner.apply_voice_take(&target, &bytes).unwrap();
        }
        let after = owner.current_document().unwrap();
        assert_eq!(after.media_pool.len(), 2);
        let samples = owner
            .store()
            .unwrap()
            .manual_playback_inputs(after.clone(), owner.current_inputs_ref())
            .unwrap()
            .test_audio_samples()
            .unwrap();
        assert!(samples.iter().any(|sample| *sample < -0.3));
        assert_saved_media(&owner);
        if lookup == 2 {
            result.unwrap();
        }
        assert_eq!(
            owner.active_bundle().unwrap().issuers.len(),
            before_issuers + 1
        );
        let pool = owner.core().history_pool().clone();
        drop(owner);
        let reopened = Ja1EditingSession::open(&dir.path("sound.kinewright"), &pool).unwrap();
        assert_eq!(reopened.current_document().unwrap(), after);
        edit(&reopened, Command::Undo);
        assert_eq!(reopened.current_document().unwrap(), before);
    }
}
