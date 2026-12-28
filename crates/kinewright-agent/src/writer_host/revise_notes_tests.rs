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
    identity: ExecutionIdentity,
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
#[derive(Clone, Copy)]
enum Recut {
    Close,
    Both,
    Nested,
    Trim,
    Split,
    Insert,
    Overwrite,
    Scripted,
    Exposure,
}
fn recut_notes() -> RecutNotes {
    recut_notes_for(Recut::Close)
}
fn recut_notes_for(case: Recut) -> RecutNotes {
    recut_notes_before_revise(case, |_, _| {})
}
#[allow(
    clippy::too_many_lines,
    reason = "One saved project goes from the published version to the Director's prompt"
)]
fn recut_notes_before_revise(
    case: Recut,
    before: impl FnOnce(&Fixture, &ReviseRequest),
) -> RecutNotes {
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
    if matches!(case, Recut::Exposure) {
        recut_save(
            &f,
            vec![Operation::AddEffect {
                clip: opening,
                effect: recut_exposure(-100),
            }],
        );
    }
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
    if matches!(case, Recut::Nested) {
        recut_save(
            &f,
            vec![Operation::MakeComposite {
                composite: kinewright_core::CompositeId(1),
                name: "Close".into(),
                clips: vec![close],
            }],
        );
    }
    if matches!(case, Recut::Trim) {
        recut_save(
            &f,
            vec![Operation::TrimClip {
                clip: close,
                new_source: TimeCode::ZERO..TimeCode(18),
            }],
        );
    }
    if matches!(case, Recut::Split | Recut::Insert | Recut::Overwrite) {
        let at = TimeCode(34);
        let edit = if matches!(case, Recut::Split) {
            Operation::SplitClip { clip: close, at }
        } else {
            Operation::ThreePointEdit {
                track: TrackId(1),
                asset: recording.id,
                source_in: Some(TimeCode::ZERO),
                source_out: Some(TimeCode(2)),
                timeline_in: Some(at),
                timeline_out: None,
                mode: if matches!(case, Recut::Insert) {
                    kinewright_core::ThreePointMode::Insert
                } else {
                    kinewright_core::ThreePointMode::Overwrite
                },
            }
        };
        recut_save(&f, vec![edit]);
    }
    let mut revision_refs = vec![lift.0.clone()];
    if matches!(case, Recut::Both) {
        revision_refs.push(shorten.0.clone());
    }
    if matches!(case, Recut::Scripted | Recut::Exposure) {
        configure_director(&f);
    } else {
        // As in c5_tests, select a real Director without launching it.
        f.host
            .owner
            .upgrade()
            .unwrap()
            .lock()
            .unwrap()
            .qualification_director = Some(crate::orchestration::adapters::codex_candidate());
    }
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
                            revision_refs,
                        },
                        request: request.clone(),
                    },
                },
            })
            .unwrap(),
        "RECUT_NOTE_SUBMITTED",
    );
    before(&f, &request);
    let accepted = revise_result(revise(&f, &f.editor, &request), "RECUT_ACCEPTED");
    let ReviseResult::Accepted { run_id, .. } = &accepted else {
        panic!("RECUT_ACCEPTED: {accepted:?}")
    };
    let state = f.projection(&run_of(run_id));
    assert!(state.attempts.is_empty(), "RECUT_NEVER_LAUNCHES");
    let task = state.tasks[0].clone();
    let admitted = recut_prepare_director(&f, &state);
    let identity = admitted.identity();
    let host = f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let store = host.owner().unwrap().store().unwrap();
    let assignment = store.read_evidence(&task.brief.assignment).unwrap();
    let prompt = host
        .codex_prompt(Some(identity), &task, &assignment, &te12_fixed_context())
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
        identity: identity.clone(),
        task,
    }
}

fn recut_prepare_director(
    f: &Fixture,
    state: &RunProjection,
) -> crate::orchestration::AdmittedAttempt {
    let producer = f.producer(&state.run);
    let host = f.host.owner.upgrade().unwrap();
    let mut host = host.lock().unwrap();
    let (admitted, effect, _) = host
        .reserve_native_effect(&producer, &state.run)
        .unwrap()
        .unwrap();
    assert_eq!(effect, state.effects[0].id);
    host.prepare_task_endpoint(
        &producer,
        &state.run,
        &state.tasks[0].id,
        &admitted.identity().attempt,
        Duration::from_secs(300),
    )
    .unwrap();
    admitted
}

/// The new location must leave the submitted revision and its original evidence intact.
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

    assert_eq!(
        r.prompt["data"]["overview"]["duration"],
        serde_json::json!(recut_document(&r.f).duration)
    );
    let note = &r.prompt["data"]["notes"][0];
    assert_eq!(note["text"], LIFT, "RECUT_SELECTED_NOTE");
    let target = &note["target"];
    assert_eq!(target["status"], "mapped", "RECUT_NOTE_TARGET");
    assert_eq!(target["spatial"], "exact");
    assert_eq!(target["placement"], "same_use_and_range");
    assert_eq!(target["clip_id"], r.close.0);
    assert_eq!(target["frame"], 30);
    assert_eq!(target["track_id"], 1);
    assert_eq!(
        target["asset_id"],
        recut_document(&r.f).clip(r.close).unwrap().asset.0
    );
}

#[test]
fn recut_note_distinguishes_the_marked_frame_from_the_whole_shot() {
    for (case, tail_start) in [
        (Recut::Trim, None),
        (Recut::Split, Some(18)),
        (Recut::Insert, Some(18)),
        (Recut::Overwrite, Some(20)),
    ] {
        let r = recut_notes_for(case);
        let doc = recut_document(&r.f);
        let piece = doc.clip(r.close).unwrap();
        assert_eq!(piece.source_range.end.0, 18);
        let tail = doc.tracks[0].clips.iter().find(|clip| {
            clip.id != piece.id && clip.asset == piece.asset && clip.source_range.end.0 == 24
        });
        assert_eq!(tail.map(|clip| clip.source_range.start.0), tail_start);
        let note = &r.prompt["data"]["notes"][0];
        assert_eq!(note["anchor"]["frame"], 38);
        let target = &note["target"];
        assert_eq!(target["status"], "mapped");
        assert_eq!(target["frame"], 30);
        assert_eq!(target["clip_id"], r.close.0);
        let placement = if tail_start.is_some() {
            "frame_only"
        } else {
            "same_use_changed_range"
        };
        assert_eq!(target["placement"], placement);
        assert!(target.get("exposure_scope").is_none());
    }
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
            .codex_prompt(
                Some(&r.identity),
                &r.task,
                b"follow up",
                &te12_fixed_context(),
            )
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
fn recut_note_locations_fit_or_drop_as_a_group() {
    use crate::job_guardian::protocol::INPUT_BYTES;
    let r = recut_notes_for(Recut::Both);
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let render = |len: usize| {
        host.codex_prompt(
            Some(&r.identity),
            &r.task,
            &vec![b'x'; len],
            &te12_fixed_context(),
        )
        .unwrap()
    };
    // Without a pinned Colour offer, the original notes remain usable.
    let busy = host
        .owner()
        .unwrap()
        .core()
        .history_pool()
        .workspace(kinewright_project::operation_history::Role::Ordinary)
        .unwrap();
    let fallback: serde_json::Value = serde_json::from_slice(&render(0)).unwrap();
    drop(busy);
    let unresolved = serde_json::json!({"status":"unresolved"});
    assert_eq!(fallback["data"]["notes"][0]["target"], unresolved);
    assert_eq!(fallback["data"]["notes"][1]["target"], unresolved);

    let full = render(0);
    let mut original: serde_json::Value = serde_json::from_slice(&full).unwrap();
    let notes = original["data"]["notes"].as_array_mut().unwrap();
    assert_eq!(notes.len(), 2);
    assert!(
        notes
            .iter()
            .all(|n| n["target"].get("exposure_scope").is_none())
    );
    assert_eq!(notes[0]["target"]["status"], "mapped");
    assert_eq!(notes[1]["target"]["status"], "exact");
    assert_eq!(notes[0]["target"]["placement"], "same_use_and_range");
    assert_eq!(notes[1]["target"]["placement"], "same_use_changed_range");
    for note in notes {
        note.as_object_mut().unwrap().remove("target");
    }
    let room = INPUT_BYTES - full.len();
    let bare = INPUT_BYTES - original.to_string().len();
    let exact = render(room);
    assert_eq!(exact.len(), INPUT_BYTES);
    let data = serde_json::from_slice::<serde_json::Value>(&exact).unwrap();
    assert_eq!(data["data"]["notes"], r.prompt["data"]["notes"]);
    // One more byte would still leave room for either target alone.
    for len in [room + 1, bare - 1, bare] {
        let bytes = render(len);
        assert_eq!(bytes.len(), INPUT_BYTES - (bare - len));
        original["data"]["payload"] = serde_json::json!("x".repeat(len));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&bytes).unwrap(),
            original
        );
    }
}

#[test]
fn recut_note_does_not_pair_an_inner_track_with_a_main_timeline_frame() {
    let r = recut_notes_for(Recut::Nested);
    let places = recut_session(&r.f, |owner| {
        owner
            .resolve_feedback(
                &kinewright_project::studio_records::ResolveFeedback {
                    comment_revision_ref: r.lift.0.clone(),
                    candidate_checkpoint_ref: r.task.brief.scope.base.checkpoint.clone(),
                    beat_map_ref: None,
                },
                None,
            )
            .unwrap()
            .candidates
            .clone()
    });
    assert_eq!(places.len(), 1);
    assert_eq!((places[0].clip, places[0].frame), (r.close, 30));
    assert_eq!(
        r.prompt["data"]["notes"][0]["target"],
        serde_json::json!({"status":"unresolved"})
    );
}

#[test]
fn recut_note_requires_a_live_attempt() {
    let r = recut_notes();
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let endpoint = host.hooks.runs[&r.identity.run].tasks[&r.task.id].endpoint();
    let withheld = |id: &ExecutionIdentity| {
        let bytes = host
            .codex_prompt(Some(id), &r.task, b"follow up", &te12_fixed_context())
            .unwrap();
        let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(data["data"]["overview"]["omitted"], true);
        assert_eq!(
            data["data"]["notes"][0]["target"],
            serde_json::json!({"status":"unresolved"})
        );
    };
    let mut stale = r.identity.clone();
    stale.attempt = AttemptId(kinewright_project::bundle_records::SessionId::fresh().unwrap());
    withheld(&stale);
    let mut wrong_run = r.identity.clone();
    wrong_run.run = RunId(kinewright_project::bundle_records::SessionId::fresh().unwrap());
    withheld(&wrong_run);
    endpoint.set_paused(true);
    withheld(&r.identity);
    endpoint.set_paused(false);
    endpoint.revoke();
    withheld(&r.identity);
}

fn recut_blocked_prompt(
    r: &RecutNotes,
    pump: &mut crate::effect_pump::EffectPump<Fix3Launcher>,
) -> kinewright_project::operation_history::Workspace {
    let admitted = native_admitted(&r.f, &r.identity);
    let (profile, _, scratch) = native_profile(&r.f, &admitted);
    let run = &r.identity.run;
    let before = r.f.projection(run);
    let host = r.f.host.owner.upgrade().unwrap();
    let producer = r.f.producer(run);
    let now = native_now(&r.f, run);
    let pool = recut_session(&r.f, |owner| owner.core().history_pool().clone());
    let busy = pool
        .workspace(kinewright_project::operation_history::Role::Ordinary)
        .unwrap();
    let blocked = host.lock().unwrap().charge_native_invocation(
        &producer,
        &admitted,
        profile,
        &before.effects[0].id,
        crate::orchestration::adapters::SendKind::OpeningAssignment,
        now,
    );
    let error = blocked
        .err()
        .expect("charged the prompt without its pinned offer");
    assert!(
        matches!(&error, HostError::Refused(detail) if detail.code == "history_backpressure"),
        "{error:?}"
    );
    assert_eq!(r.f.projection(run), before);

    std::fs::remove_dir_all(scratch).unwrap();
    // The same reader can still be busy when the host checkpoints the
    // unsent attempt. Only cleanup may run until the workspace is free.
    pump.reconcile_failure(
        &host,
        &r.identity,
        &before.effects[0].id,
        std::io::Error::other(error),
        Instant::now(),
    )
    .unwrap();
    busy
}

#[test]
fn recut_note_keeps_the_editors_pause_or_stop_during_cleanup() {
    for action in [RunAction::Pause, RunAction::Stop] {
        let r = recut_notes_for(Recut::Scripted);
        let run = &r.identity.run;
        let (mut pump, sent) = fix3_pump(&r.f, run, None);
        let busy = recut_blocked_prompt(&r, &mut pump);
        ok(
            r.f.editor
                .request(HostCommand::DispatchOrchestration {
                    request: Box::new(r.f.control(&r.f.editor, run, action.clone())),
                })
                .unwrap(),
            "RECUT_CONTROL",
        );
        drop(busy);
        pump.tick().unwrap();
        let state = r.f.projection(run);
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert_eq!(state.wait, RunWait::None);
        assert_eq!(state.cleanup, RunCleanup::Settled);
        if action == RunAction::Pause {
            assert_eq!(state.phase, RunPhase::Paused);
            assert_eq!(state.effects[0].state, EffectState::Pending);
            assert!(crate::orchestration::machine::eligible(
                &state,
                &RunAction::Continue
            ));
        } else {
            assert_eq!(state.phase, RunPhase::Finished);
            assert_eq!(state.effects[0].state, EffectState::Disposed);
        }
    }
}

#[test]
fn recut_note_reaches_the_charged_assignment() {
    let r = recut_notes_for(Recut::Scripted);
    let run = &r.identity.run;
    let host = r.f.host.owner.upgrade().unwrap();
    let before = r.f.projection(run);
    let (mut pump, sent) = fix3_pump(&r.f, run, None);
    let busy = recut_blocked_prompt(&r, &mut pump);
    host.lock().unwrap().native_readiness_checks = Some(Arc::new(Te15Readiness {
        host: r.f.host.owner.clone(),
        ..Te15Readiness::default()
    }));
    let mut retry_after_cleanup = |busy| {
        pump.tick().unwrap();
        let blocked = r.f.projection(run);
        assert_eq!(blocked.effects, before.effects);
        assert_eq!(
            blocked.attempts.last().unwrap().state,
            AttemptState::Reserved
        );
        assert_eq!(b201_page(&r.f, run).wait_reason, None);
        drop(busy);
        pump.tick().unwrap();
        assert_eq!(sent.load(std::sync::atomic::Ordering::SeqCst), 0);
        let recovered = r.f.projection(run);
        assert_eq!(recovered.effects, before.effects);
        assert_eq!(recovered.cleanup, RunCleanup::Settled);
        assert_eq!(
            b201_page(&r.f, run).wait_reason.as_deref(),
            Some(super::super::task_preparation::HOST_RETRY)
        );
        fix3_continue(&r.f, run);
    };
    retry_after_cleanup(busy);
    // On Continue the Director already has saved history. Preparing it
    // and retiring the new attempt can hit the same busy workspace.
    let pool = recut_session(&r.f, |owner| owner.core().history_pool().clone());
    retry_after_cleanup(
        pool.workspace(kinewright_project::operation_history::Role::Ordinary)
            .unwrap(),
    );
    let retry = recut_prepare_director(&r.f, &before);
    let (profile, _, scratch) = native_profile(&r.f, &retry);
    let invocation = native_charge(&r.f, &retry, profile);
    let after = r.f.projection(run);
    let accounting = host
        .lock()
        .unwrap()
        .native_accounting(&after)
        .unwrap()
        .unwrap();
    let sends = &accounting.tasks[0].sends;
    assert_eq!(sends.len(), 1);
    assert_eq!(sends[0].attempt, retry.identity().attempt.0);
    let input: serde_json::Value = serde_json::from_slice(invocation.invocation().bytes()).unwrap();
    let notes = &input["data"]["notes"];
    assert_eq!(notes, &r.prompt["data"]["notes"]);
    assert_eq!(
        notes[0]["target"]["exposure_scope"]["operations"],
        serde_json::json!(["note_exposure"])
    );
    assert!(
        input["instructions"]
            .as_str()
            .unwrap()
            .contains("target.exposure_scope")
    );
    assert_eq!(notes[0]["target"]["clip_id"], r.close.0);
    assert_eq!(notes[0]["target"]["frame"], 30);
    std::fs::remove_dir_all(scratch).unwrap();
}

#[test]
fn recut_note_does_not_follow_a_recreated_clip_after_reopen() {
    use kinewright_core::{Command, Operation};
    let r = recut_notes();
    let run = &r.identity.run;
    let core = te13_core(&r.f, run, &r.task.id);
    let doc = recut_document(&r.f);
    let sound = &doc.tracks[1].clips[0];
    let restore = |index: usize, clip: &kinewright_core::Clip| Operation::AddClip {
        track: doc.tracks[index].id,
        asset: clip.asset,
        at: clip.timeline_start,
        source: clip.source_range.clone(),
    };
    // Remove the higher numbered audio placement too so AddClip reuses both IDs.
    core.request(Command::DoBatch(vec![
        Operation::DeleteClip { clip: sound.id },
        Operation::DeleteClip { clip: r.close },
        restore(0, doc.clip(r.close).unwrap()),
        restore(1, sound),
    ]))
    .unwrap();
    drop(core);
    let producer = r.f.producer(run);
    let host = r.f.host.owner.upgrade().unwrap();
    let mut host = host.lock().unwrap();
    let saved = host
        .checkpoint_task_history(&producer, run, &r.task.id)
        .unwrap();
    let previous = host
        .hooks
        .runs
        .get_mut(run)
        .unwrap()
        .tasks
        .remove(&r.task.id)
        .unwrap();
    let authority = previous.endpoint().authority().clone();
    previous.endpoint().revoke();
    assert!(
        previous
            .release_checkpointed(host.owner_mut().unwrap())
            .unwrap()
    );
    let reopened = crate::orchestration::tasks::EditorTask::reopen(
        host.owner_mut().unwrap(),
        r.task.brief.clone(),
        authority,
        saved.source.branch,
        &saved.base_ref,
        None,
    )
    .unwrap();
    let history = reopened.core().export_history().unwrap();
    assert_eq!(*history.history().document, doc);
    assert_eq!(history.history().undo.len(), 1);
    assert!(!reopened.had_approved_edit());
    host.hooks
        .runs
        .get_mut(run)
        .unwrap()
        .tasks
        .insert(r.task.id.clone(), reopened);
    let bytes = host
        .codex_prompt(
            Some(&r.identity),
            &r.task,
            b"follow up",
            &te12_fixed_context(),
        )
        .unwrap();
    let data: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(
        data["data"]["overview"]["duration"],
        serde_json::json!(doc.duration)
    );
    assert_eq!(
        data["data"]["notes"][0]["target"],
        serde_json::json!({"status":"unresolved"})
    );
}

#[test]
fn recut_note_needs_the_same_head_and_an_in_scope_clip_track_and_asset() {
    let r = recut_notes();
    let doc = recut_document(&r.f);
    let asset = doc.clip(r.close).unwrap().asset;
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    // Contention can start after the task snapshot succeeded, while opening
    // the note's two immutable checkpoints.
    let mut notes = host.prompt_notes(&r.task).unwrap();
    let busy = host
        .owner()
        .unwrap()
        .core()
        .history_pool()
        .workspace(kinewright_project::operation_history::Role::Ordinary)
        .unwrap();
    assert!(
        matches!(host.locate_prompt_notes(&r.task, Some(&doc), &mut notes, true),
        Err(HostError::Refused(detail)) if detail.code == "history_backpressure")
    );
    drop(busy);
    let locate = |task: &TaskRecord| {
        let mut notes = host.prompt_notes(task).unwrap();
        host.locate_prompt_notes(task, Some(&doc), &mut notes, true)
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
