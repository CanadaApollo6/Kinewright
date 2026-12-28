// A lighting note on the second use of a recording, sent after a recut.
// Included by hooks_tests.rs (Linux).
const LIFT: &str = "The close shot is too dark. Lift it a little. Keep the opening as it is.";
const LIFT_LATER: &str = "Private rewrite: warm the close shot as well.";
const SHORTEN: &str = "Private: shorten the opening some other day.";

/// The recording plays at 0..24 and again at 24..48. The recut keeps 0..16 of
/// the opening and closes the gap, so the second use starts at 16.
struct RecutNotes {
    f: Fixture,
    opening: kinewright_core::ClipId,
    close: kinewright_core::ClipId,
    version: kinewright_project::studio_records::SnapshotKey,
    lift: (
        ObjectRef,
        kinewright_project::studio_records::FeedbackRevision,
    ),
    /// The newer lighting revision and the note on the opening, never sent.
    unsent: [(
        ObjectRef,
        kinewright_project::studio_records::FeedbackRevision,
    ); 2],
    request: ReviseRequest,
    accepted: ReviseResult,
    task: TaskRecord,
    prompt: serde_json::Value,
}
fn recut_session<T>(f: &Fixture, act: impl FnOnce(&mut Ja1EditingSession) -> T) -> T {
    let host = f.host.owner.upgrade().unwrap();
    let mut host = host.lock().unwrap();
    act(host.owner_mut().unwrap())
}
fn recut_save(f: &Fixture, edits: Vec<kinewright_core::Operation>) {
    recut_session(f, |owner| {
        owner
            .core()
            .request(kinewright_core::Command::DoBatch(edits))
            .unwrap();
    });
    let snapshot = host_snapshot_for_test(&f.host);
    ok(
        f.editor.request(HostCommand::Save { snapshot }).unwrap(),
        "RECUT_SAVED",
    );
}
fn recut_document(f: &Fixture) -> Document {
    recut_session(f, |owner| {
        (*owner.core().export_history().unwrap().history().document).clone()
    })
}
/// Save a note's words and return the exact revision the project keeps.
fn recut_note(
    f: &Fixture,
    mut revision: kinewright_project::studio_records::FeedbackRevision,
    text: &str,
) -> (
    ObjectRef,
    kinewright_project::studio_records::FeedbackRevision,
) {
    revision.original_text_ref = ok(
        f.editor
            .request(HostCommand::AdmitFeedbackEvidence {
                kind: kinewright_project::studio_records::FeedbackEvidenceKind::Text,
                bytes: text.into(),
            })
            .unwrap(),
        "RECUT_NOTE_TEXT",
    )
    .feedback_evidence
    .unwrap();
    let change = MetadataChange::SaveFeedback(revision.clone());
    let reply = ok(
        f.editor
            .request(metadata_request(f, &f.editor, change))
            .unwrap(),
        "RECUT_NOTE_SAVED",
    );
    let ReceiptResult::Metadata {
        result: MetadataResult::Feedback(reference),
    } = reply.metadata.unwrap().result
    else {
        panic!("RECUT_NOTE_SAVED")
    };
    (reference, revision)
}
#[allow(
    clippy::too_many_lines,
    reason = "One saved project goes from the published version to the Director's prompt"
)]
fn recut_notes() -> RecutNotes {
    use kinewright_core::{Operation, TimeCode, Track, TrackId, TrackKind};
    use kinewright_project::studio_records::{
        CommentId, FeedbackAnchor, FeedbackRevision, FeedbackTarget, FrameRate, Orientation,
    };
    let track = |id, kind| Track {
        id: TrackId(id),
        name: None,
        kind,
        sync_lock: false,
        clips: vec![],
    };
    let f = Fixture::with_document(
        false,
        Document {
            fps: kinewright_core::Rational::new(24, 1).unwrap(),
            resolution: (320, 180),
            tracks: vec![track(1, TrackKind::Video), track(2, TrackKind::Audio)],
            ..Document::default()
        },
    );
    let recording = f.temp.path("recording.mp4");
    s5_c6_generate_bt709_clip(&recording, 24);
    let commentary = f.temp.path("commentary.wav");
    std::fs::write(
        &commentary,
        kinewright_media::test_support::wav_f32(&vec![0.25; 80_000], 48_000, 1),
    )
    .unwrap();
    let (recording, commentary) = recut_session(&f, |owner| {
        (
            owner.import_owned_media(&recording).unwrap().0,
            owner.import_owned_media(&commentary).unwrap().0,
        )
    });
    let place = |track, asset: &kinewright_core::MediaAsset, at, end| Operation::AddClip {
        track: TrackId(track),
        asset: asset.id,
        at: TimeCode(at),
        source: TimeCode::ZERO..end,
    };
    recut_save(
        &f,
        vec![
            place(1, &recording, 0, TimeCode(24)),
            place(1, &recording, 24, TimeCode(24)),
            place(2, &commentary, 0, commentary.duration),
        ],
    );
    let published = recut_document(&f);
    let [opening, close] = published.tracks[0].clips.as_slice() else {
        panic!("RECUT_TWO_USES")
    };
    let (opening, close) = (opening.id, close.id);
    let version = s5_review_version(&f.host);
    let occurrences = recut_session(&f, |owner| {
        let bundle = owner.review_bundle().unwrap();
        let snapshot = bundle.read_snapshot(&version).unwrap();
        let reader = bundle
            .store()
            .read_record::<kinewright_project::bundle_records::BranchCheckpoint>(
                &snapshot.descriptor.checkpoint_ref,
            )
            .unwrap()
            .open(bundle.store(), bundle.history_pool())
            .unwrap()
            .into_reader()
            .unwrap();
        let depth = reader.history().undo().len();
        let boundary = reader.into_boundary(depth).unwrap();
        boundary.lineage().occurrences.clone()
    });
    let evidence = |bytes: &[u8]| recut_session(&f, |owner| owner.admit_host_grant(bytes).unwrap());
    let (strokes_ref, frame_proof_ref) = (evidence(b"[[[0.5,0.5]]]"), evidence(b"{\"proof\":1}"));
    let on = |clip, frame| FeedbackRevision {
        comment_id: CommentId::fresh().unwrap(),
        revision: 1,
        predecessor: None,
        anchor: FeedbackAnchor {
            snapshot: version.clone(),
            frame,
            fps: FrameRate {
                numerator: 24,
                denominator: 1,
            },
            raster_size: [320, 180],
            orientation: Orientation::Upright,
            target: Some(FeedbackTarget {
                local_clip_id: clip,
                occurrence_id: Some(occurrences[&clip].clone()),
                local_frame: Some(14),
            }),
            source_ref: None,
            script_beat_id: None,
        },
        original_text_ref: strokes_ref.clone(),
        strokes_ref: strokes_ref.clone(),
        frame_proof_ref: frame_proof_ref.clone(),
        voice_ref: None,
        transcript_revision: None,
    };
    // Both notes mark source frame 14, so only the occurrence tells them apart.
    let lift = recut_note(&f, on(close, 38), LIFT);
    let shorten = recut_note(&f, on(opening, 14), SHORTEN);
    let mut later = lift.1.clone();
    later.revision = 2;
    later.predecessor = Some(lift.0.clone());
    let later = recut_note(&f, later, LIFT_LATER);

    recut_save(
        &f,
        vec![
            Operation::TrimClip {
                clip: opening,
                new_source: TimeCode::ZERO..TimeCode(16),
            },
            Operation::MoveClip {
                clip: close,
                to_track: TrackId(1),
                to: TimeCode(16),
            },
        ],
    );
    // As in c5_tests: the real Director choice, on a host that cannot launch it.
    f.host
        .owner
        .upgrade()
        .unwrap()
        .lock()
        .unwrap()
        .qualification_director = Some(crate::orchestration::adapters::codex_candidate());
    let issued = Fixture::issue(&f.editor);
    let request = ReviseRequest {
        command_id: issued.envelope.id.clone(),
        batch_id: FeedbackBatchId::fresh().unwrap(),
        expected_candidate_head: recut_session(&f, |owner| {
            owner.manual_checkpoint().unwrap().1.head_id
        }),
    };
    ok(
        f.editor
            .request(HostCommand::Metadata {
                envelope: issued.envelope,
                update: MetadataUpdate {
                    expected_root_generation: issued.root_generation,
                    change: MetadataChange::SubmitBatch {
                        batch: FeedbackBatch {
                            batch_id: request.batch_id.clone(),
                            revision_refs: vec![lift.0.clone()],
                        },
                        request: request.clone(),
                    },
                },
            })
            .unwrap(),
        "RECUT_NOTE_SUBMITTED",
    );
    let accepted = revise_result(revise(&f, &f.editor, &request), "RECUT_ACCEPTED");
    let ReviseResult::Accepted { run_id, .. } = &accepted else {
        panic!("RECUT_ACCEPTED: {accepted:?}")
    };
    let state = f.projection(&run_of(run_id));
    assert!(state.attempts.is_empty(), "RECUT_NEVER_LAUNCHES");
    let task = state.tasks[0].clone();
    let producer = f.producer(&state.run);
    let host = f.host.owner.upgrade().unwrap();
    let mut host = host.lock().unwrap();
    let (admitted, _, _) = host
        .reserve_native_effect(&producer, &state.run)
        .unwrap()
        .unwrap();
    let identity = admitted.identity();
    host.prepare_task_endpoint(
        &producer,
        &state.run,
        &task.id,
        &identity.attempt,
        Duration::from_secs(300),
    )
    .unwrap();
    let store = host.owner().unwrap().store().unwrap();
    let assignment = store.read_evidence(&task.brief.assignment).unwrap();
    let prompt = host
        .codex_prompt(&task, &assignment, &te12_fixed_context())
        .unwrap();
    RecutNotes {
        prompt: serde_json::from_slice(&prompt).unwrap(),
        f,
        opening,
        close,
        version,
        lift,
        unsent: [later, shorten],
        request,
        accepted,
        task,
    }
}

/// What must hold with or without a target beside the note.
#[test]
fn recut_note_reaches_the_director_untouched_and_alone() {
    use kinewright_project::studio_records::TemporalStatus;
    let r = recut_notes();
    let data = &r.prompt["data"];
    assert_eq!(r.task.brief.role, Role::Director, "RECUT_DIRECTOR");
    assert_eq!(
        data["brief"],
        serde_json::to_value(&r.task.brief).unwrap(),
        "RECUT_DIRECTOR"
    );

    // The one selected revision, exactly as it was saved on the old version.
    let (reference, saved) = &r.lift;
    let notes = data["notes"].as_array().unwrap();
    assert_eq!(notes.len(), 1, "RECUT_SELECTED_NOTE");
    assert_eq!(notes[0]["text"], LIFT, "RECUT_SELECTED_NOTE");
    assert_eq!(
        notes[0]["detail_ref"],
        serde_json::to_value(reference).unwrap(),
        "RECUT_SELECTED_NOTE"
    );
    assert_eq!(
        notes[0]["anchor"],
        serde_json::to_value(&saved.anchor).unwrap(),
        "RECUT_ORIGINAL_ANCHOR"
    );
    assert_eq!(saved.anchor.frame, 38, "RECUT_ORIGINAL_ANCHOR");
    let kept = recut_session(&r.f, |owner| {
        owner.read_feedback(reference).unwrap().revision.clone()
    });
    assert_eq!(&kept, saved, "RECUT_ORIGINAL_ANCHOR");

    // Neither the newer lighting revision nor the opening's note leaks.
    let prompt = r.prompt.to_string();
    for (reference, revision) in &r.unsent {
        for private in [&reference.sha256, &revision.original_text_ref.sha256] {
            assert!(!prompt.contains(private.as_str()), "RECUT_PRIVATE_NOTES");
        }
    }
    for private in [LIFT_LATER, SHORTEN, r.unsent[1].1.comment_id.as_str()] {
        assert!(!prompt.contains(private), "RECUT_PRIVATE_NOTES: {private}");
    }

    let again = revise_result(revise(&r.f, &r.f.editor, &r.request), "RECUT_REPLAY");
    assert_eq!(again, r.accepted, "RECUT_REPLAY");
    assert_eq!(run_count(&r.f), 1, "RECUT_REPLAY");

    // The run edits the recut, where the opening still shows the marked source
    // frame. Only the note's occurrence settles on one clip.
    let base = &r.task.brief.scope.base;
    let manual = recut_session(&r.f, |owner| owner.manual_checkpoint().unwrap().1);
    assert_eq!(
        base.document_hash, manual.document_ref.sha256,
        "RECUT_CANDIDATE"
    );
    assert_ne!(
        base.document_hash, r.version.document_hash,
        "RECUT_CANDIDATE"
    );
    let marked = kinewright_core::TimeCode(14);
    let recut = recut_document(&r.f);
    assert!(
        recut.tracks[0]
            .clips
            .iter()
            .all(|clip| clip.source_range.contains(&marked)),
        "RECUT_BOTH_USES_SHOW_THE_FRAME"
    );
    let mapped = |note: &ObjectRef| {
        recut_session(&r.f, |owner| {
            let mapped = owner
                .resolve_feedback(
                    &kinewright_project::studio_records::ResolveFeedback {
                        comment_revision_ref: note.clone(),
                        candidate_checkpoint_ref: base.checkpoint.clone(),
                        beat_map_ref: None,
                    },
                    None,
                )
                .unwrap();
            let places: Vec<_> = mapped
                .candidates
                .iter()
                .map(|c| (c.clip, c.frame))
                .collect();
            (mapped.resolution.temporal, places)
        })
    };
    assert_eq!(
        mapped(&r.lift.0),
        (TemporalStatus::Mapped, vec![(r.close, 30)]),
        "RECUT_MAPPER"
    );
    assert_eq!(
        mapped(&r.unsent[1].0),
        (TemporalStatus::Exact, vec![(r.opening, 14)]),
        "RECUT_MAPPER"
    );
}

/// The Director is told where the note sits in the cut it edits: the second
/// use, at its new time.
#[test]
fn recut_note_names_its_place_in_the_cut_the_director_edits() {
    let r = recut_notes();
    assert_eq!(
        r.prompt["data"]["overview"]["duration"],
        serde_json::json!(recut_document(&r.f).duration)
    );
    let note = &r.prompt["data"]["notes"][0];
    assert_eq!(note["text"], LIFT, "RECUT_SELECTED_NOTE");
    let target = &note["target"];
    assert_eq!(target["status"], "mapped", "RECUT_NOTE_TARGET");
    assert_eq!(target["clip_id"], r.close.0);
    assert_eq!(target["frame"], 30);
    assert_eq!(target["track_id"], 1);
    assert_eq!(
        target["asset_id"],
        recut_document(&r.f).clip(r.close).unwrap().asset.0
    );
}

#[test]
fn recut_note_withholds_the_old_location_if_the_task_cut_changes() {
    let r = recut_notes();
    let ReviseResult::Accepted { run_id, .. } = &r.accepted else {
        unreachable!()
    };
    let core = te13_core(&r.f, &run_of(run_id), &r.task.id);
    // Model a changed task document between sends, without advancing the candidate.
    core.request(kinewright_core::Command::Do(
        kinewright_core::Operation::DeleteClip { clip: r.close },
    ))
    .unwrap();
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let prompt: serde_json::Value = serde_json::from_slice(
        &host
            .codex_prompt(&r.task, b"follow up", &te12_fixed_context())
            .unwrap(),
    )
    .unwrap();
    assert_ne!(
        prompt["data"]["overview"]["revision"],
        r.prompt["data"]["overview"]["revision"]
    );
    let note = &prompt["data"]["notes"][0];
    assert_eq!(note["text"], LIFT);
    assert_eq!(note["anchor"]["frame"], 38);
    assert_eq!(note["target"], serde_json::json!({"status":"unresolved"}));
}

#[test]
fn recut_note_keeps_the_original_packet_when_the_location_would_exceed_the_limit() {
    let r = recut_notes();
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let render = |payload: &[u8]| {
        host.codex_prompt(&r.task, payload, &te12_fixed_context())
            .unwrap()
    };
    let mut original: serde_json::Value = serde_json::from_slice(&render(b"")).unwrap();
    let note = &mut original["data"]["notes"][0];
    assert!(note.as_object_mut().unwrap().remove("target").is_some());
    let payload =
        vec![b'x'; crate::job_guardian::protocol::INPUT_BYTES - original.to_string().len()];
    let at_limit = render(&payload);
    assert_eq!(at_limit.len(), crate::job_guardian::protocol::INPUT_BYTES);
    original["data"]["payload"] = serde_json::json!(String::from_utf8(payload).unwrap());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&at_limit).unwrap(),
        original
    );
}

#[test]
fn recut_note_needs_the_same_head_and_an_in_scope_clip_track_and_asset() {
    let r = recut_notes();
    let doc = recut_document(&r.f);
    let asset = doc.clip(r.close).unwrap().asset;
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let locate = |task: &TaskRecord| {
        let mut notes = host.prompt_notes(task).unwrap();
        host.locate_prompt_notes(task, Some(&doc), &mut notes)
            .unwrap();
        notes[0]["target"].take()
    };
    assert_eq!(locate(&r.task)["clip_id"], r.close.0);
    let unresolved = serde_json::json!({"status":"unresolved"});
    for key in [
        format!("clip:{}", r.close),
        "track:1".to_owned(),
        format!("asset:{asset}"),
    ] {
        let mut task = r.task.clone();
        assert!(task.brief.scope.objects.remove(&key));
        assert_eq!(locate(&task), unresolved, "{key}");
    }
    let mut off_track = r.task.clone();
    assert!(off_track.brief.scope.tracks.remove("track:1"));
    assert_eq!(locate(&off_track), unresolved);

    // A matching document can belong to a different history.
    let mut stale = r.task.clone();
    stale.brief.scope.base.head = kinewright_project::bundle_records::HeadId::fresh().unwrap();
    assert_eq!(locate(&stale), unresolved);
}
