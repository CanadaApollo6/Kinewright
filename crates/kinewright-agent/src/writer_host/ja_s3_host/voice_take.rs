use super::*;
use kinewright_core::{
    ClipId, Command, Event, MAIN_TIMELINE, Operation, Track, TrackId, TrackKind,
};
use kinewright_media::{test_support::TempDirectory, voice_take::wav};
use kinewright_project::editing_session::VoiceTakeTarget;

fn recording(temp: &TempDirectory, host: &WriterHost) -> VoiceTakeTarget {
    let owner = host.owner.upgrade().unwrap();
    let mut owner = owner.lock().unwrap();
    let project = owner.owner_mut().unwrap();
    let path = temp.path("source.wav");
    std::fs::write(&path, wav(&vec![0.25; 19_200]).unwrap()).unwrap();
    let (asset, _) = project.import_owned_media(&path).unwrap();
    std::fs::remove_file(path).unwrap();
    let frames = 123..4_924;
    let event = project
        .core()
        .request(Command::DoBatch(vec![
            Operation::AddTrack {
                track: Track {
                    id: TrackId(1),
                    kind: TrackKind::Audio,
                    name: None,
                    sync_lock: true,
                    clips: vec![],
                },
            },
            Operation::AddSampleAudio {
                track: TrackId(1),
                asset: asset.id,
                at: 301,
                source: frames.clone(),
                decoded_frames: 9_600,
            },
        ]))
        .unwrap();
    assert!(matches!(event, Event::DocumentChanged { .. }));
    project.save_active().unwrap();
    VoiceTakeTarget {
        timeline: MAIN_TIMELINE,
        revision: project.core().change_id().unwrap().revision,
        clip: ClipId(1),
        source: asset.id,
        frames,
        fingerprint: asset.source_fingerprint,
    }
}

#[test]
fn only_the_current_foreground_editor_can_prepare_valid_audio() {
    let (temp, host, _) = fixture();
    let stale = host_snapshot_for_test(&host);
    let target = recording(&temp, &host);
    let client = "a".repeat(64);
    let editor = host.client().with_manual_editor(client.clone());
    let snapshot = host_snapshot_for_test(&host);
    let bytes = wav(&vec![-0.25; 9_602]).unwrap();
    let prepare = |client, snapshot| {
        HostCommand::prepare_voice_take(client, target.clone(), &bytes, snapshot)
    };
    let command = prepare(client.clone(), snapshot.clone());
    let check = |who: &HostClient, command, operation, code: &str| {
        let reply = foreground_request(&host, who, command, operation, true);
        assert_eq!(reply.error.as_ref().map(|e| e.code.as_str()), Some(code));
        assert!(reply.manual_lease.is_none() && reply.manual_inputs.is_none());
        assert!(reply.owned_media.is_none() && reply.owned_voice_take.is_none());
    };
    check(&editor, command.clone(), Some(1), "manual_lease");
    accepted(
        editor
            .request_operation(
                HostCommand::AcquireManual {
                    client: client.clone(),
                },
                Some(1),
            )
            .unwrap(),
    );
    let before = state(&host);
    let retained = foreground_state(&host);
    check(&editor, command.clone(), None, "manual_client");
    check(&host.client(), command.clone(), Some(2), "manual_client");
    check(
        &editor,
        prepare("b".repeat(64), snapshot.clone()),
        Some(2),
        "manual_client",
    );
    check(
        &editor,
        prepare(client.clone(), stale),
        Some(2),
        "history_changed",
    );
    assert!(mcp(&editor, command.clone()).is_err());
    let mut widened = editor.bootstrap().roots;
    widened.read.push(temp.root().parent().unwrap().to_owned());
    check(
        &editor.with_roots(widened),
        command.clone(),
        Some(2),
        "root_refused",
    );
    for role in [AttachmentRole::Viewer, AttachmentRole::Producer] {
        let other = host
            .attach(format!("{role:?}"), role, host.roots.clone())
            .unwrap()
            .with_manual_editor(client.clone());
        check(&other, command.clone(), Some(2), "role_refused");
    }
    for extra in [false, true] {
        let mut malformed = command.clone();
        let HostCommand::PrepareVoiceTake { wav_base64, .. } = &mut malformed else {
            unreachable!()
        };
        if extra {
            wav_base64.push_str("AAAA");
        } else {
            wav_base64.replace_range(..1, "!");
        }
        check(&editor, malformed, Some(2), "voice_take");
    }
    let mut corrupt = bytes;
    corrupt[0] = 0;
    let refused = editor
        .request_operation(
            HostCommand::prepare_voice_take(client, target, &corrupt, snapshot),
            Some(2),
        )
        .unwrap();
    assert!(refused.error.is_some());
    let after = state(&host);
    for field in ["root", "history", "lease", "next_manual", "admitted"] {
        assert_eq!(before[field], after[field], "{field}");
    }
    assert_eq!(foreground_state(&host), retained);
}

fn assert_refused_replay(reply: HostReply) {
    assert_eq!(
        reply.error.map(|error| error.code).as_deref(),
        Some("operation_changed")
    );
    assert!(reply.manual_lease.is_none() && reply.manual_inputs.is_none());
    assert!(reply.owned_media.is_none() && reply.owned_voice_take.is_none());
}

#[test]
fn lost_voice_take_grant_replays_once_and_certifies_one_manual_batch() {
    let (temp, host, _) = fixture();
    let target = recording(&temp, &host);
    let client = "a".repeat(64);
    let editor = host.client().with_manual_editor(client.clone());
    let lease = accepted(
        editor
            .request_operation(
                HostCommand::AcquireManual {
                    client: client.clone(),
                },
                Some(1),
            )
            .unwrap(),
    )
    .manual_lease
    .unwrap();
    let snapshot = host_snapshot_for_test(&host);
    let bytes = wav(&vec![-0.25; 9_602]).unwrap();
    let prepare = |bytes: &[u8]| {
        HostCommand::prepare_voice_take(client.clone(), target.clone(), bytes, snapshot.clone())
    };
    let original = discard_foreground_reply(&host, &editor, prepare(&bytes), 2, true);
    let before_retry = state(&host);
    let conflict = foreground_request(
        &host,
        &editor,
        prepare(&wav(&vec![-0.125; 9_602]).unwrap()),
        Some(2),
        true,
    );
    assert_refused_replay(conflict);
    let objects = temp.path("a.kinewright-assets/studio/objects");
    let recording = target.fingerprint.content_sha256.as_ref().unwrap();
    for digest in [&kinewright_media::sha256_bytes(&bytes), recording] {
        let object = objects.join(digest);
        let mut stored = std::fs::read(&object).unwrap();
        assert_eq!(&kinewright_media::sha256_bytes(&stored), digest);
        stored[44] ^= 1;
        std::fs::write(&object, &stored).unwrap();
        let refused = foreground_request(&host, &editor, prepare(&bytes), Some(2), true);
        assert_refused_replay(refused);
        assert_eq!(state(&host), before_retry);
        stored[44] ^= 1;
        std::fs::write(&object, stored).unwrap();
    }
    let grant = accepted(editor.request_operation(prepare(&bytes), Some(2)).unwrap());
    assert_original_foreground(grant.clone(), &original, "same certificate on retry");
    assert_eq!(state(&host), before_retry);
    assert_eq!(host_snapshot_for_test(&host), snapshot);
    assert_eq!(grant.owned_voice_take.as_ref(), Some(&target));
    let take = grant.owned_media.unwrap();
    assert_eq!(
        take.source_fingerprint.content_sha256,
        Some(kinewright_media::sha256_bytes(&bytes))
    );
    let inputs = grant.manual_inputs.unwrap();
    assert!(inputs.entries.iter().any(|e| e.matches_media_asset(&take)));
    let renewed = grant.manual_lease.unwrap();
    assert_eq!(renewed.generation, lease.generation + 1);
    let replay = prepare(&bytes);
    let gui = Core::peer_for_test(snapshot.history).unwrap();
    let replica = Ja1EditingSession::new(temp.root(), &gui, StorageLimits::default()).unwrap();
    let permit = replica
        .bind_manual_producer(
            renewed,
            inputs,
            Arc::new(std::sync::atomic::AtomicBool::new(true)),
        )
        .unwrap();
    let operations = target.operations(&document_for_test(&gui), &take).unwrap();
    let event = permit
        .request(Command::DoBatchIfRevision {
            expected: target.revision,
            operations,
        })
        .unwrap();
    assert!(matches!(event, Event::DocumentChanged { .. }));
    let messages = permit.pending().unwrap();
    assert_eq!(messages.len(), 1);
    let committed = accepted(
        editor
            .request(HostCommand::CommitHistory { client, messages })
            .unwrap(),
    );
    assert_eq!(committed.manual_ack.len(), 1);
    let spent = foreground_request(&host, &editor, replay, Some(2), true);
    assert_refused_replay(spent);
    let owner = host.owner.upgrade().unwrap();
    let owner = owner.lock().unwrap();
    let document = document_for_test(owner.core());
    assert_eq!(document, document_for_test(&gui));
    assert_eq!(document.media_pool.len(), 2);
    let clip = &document.tracks[0].clips[0];
    assert_eq!(clip.asset, take.id);
    assert_eq!(clip.sample_audio().unwrap().source, 0..4_801);
    assert_eq!(clip.sample_audio().unwrap().at, 301);
    assert!(owner.prepared_owned_media.is_none());
}
