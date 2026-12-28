fn recut_exposure(value: i64) -> kinewright_core::Effect {
    use kinewright_core::{Effect, EffectId, ParamValue};
    Effect {
        id: EffectId(1),
        name: "primary_correction".into(),
        parameters: [("exposure_milli_stops".into(), ParamValue::Integer(value))].into(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}
fn recut_colour_brief(r: &RecutNotes) -> TaskBrief {
    let mut child = r.task.brief.clone();
    child.role = Role::Colour;
    child.scope =
        serde_json::from_value(r.prompt["data"]["notes"][0]["target"]["exposure_scope"].clone())
            .unwrap();
    child
}
fn recut_proposal(f: &Fixture, run: &RunId) -> Option<ExposureProposal> {
    let generation = || recut_session(f, |owner| owner.metadata_generation().unwrap());
    let before = generation();
    let reader = f.editor.with_roots(SessionRoots {
        read: f.host.roots.read.clone(),
        write: vec![],
    });
    let reply = reader
        .request(HostCommand::ReadExposureProposal { run: run.clone() })
        .unwrap();
    assert_eq!(generation(), before);
    ok(reply, "RECUT_PROPOSAL").exposure_proposal
}

#[test]
fn recut_note_only_the_selected_use_can_receive_a_static_exposure_adjustment() {
    let mut r = recut_notes_for(Recut::Exposure);
    // history_turn uses the fixture's default head. ReviseCut forked a new candidate.
    r.f.brief = r.task.brief.clone();
    let run = &r.identity.run;
    let director = C4Mcp::new(&r.f, run, &r.task.id);
    let instructions = r.prompt["instructions"].as_str().unwrap();
    assert!(instructions.contains("target.exposure_scope"));
    assert!(
        director
            .client
            .peer_info()
            .unwrap()
            .instructions
            .as_ref()
            .unwrap()
            .starts_with(instructions)
    );
    let baseline = recut_document(&r.f);
    assert_eq!(baseline.clip(r.opening).unwrap().effects.len(), 1);
    assert!(baseline.clip(r.close).unwrap().effects.is_empty());
    let child = recut_colour_brief(&r);
    let assignment = |brief| {
        OrchestrationCommand::AssignTask(Box::new(AssignTask {
            run: run.clone(),
            parent: r.task.id.clone(),
            brief,
        }))
    };
    let mut wrong = child.clone();
    wrong.scope.objects.remove(&format!("clip:{}", r.close));
    wrong.scope.objects.remove(&format!("effect:{}:1", r.close));
    wrong.scope.objects.insert(format!("clip:{}", r.opening));
    wrong
        .scope
        .objects
        .insert(format!("effect:{}:1", r.opening));
    let mut editor = child.clone();
    editor.role = Role::Editor;
    let mut wider = child.clone();
    wider.scope.operations.insert("add_effect".into());
    let mut unrelated = child.clone();
    unrelated.assignment = child.plan.clone();
    for rejected in [wrong, editor, wider, unrelated] {
        let denied = director.invoke("assign_task", director.control(assignment(rejected)));
        assert_eq!(denied.is_error, Some(true), "{denied:?}");
        assert_eq!(r.f.projection(run).tasks.len(), 1);
    }
    let assign = director.control(assignment(child.clone()));
    let accepted = director.invoke("assign_task", assign.clone());
    assert_eq!(accepted.is_error, Some(false), "{accepted:?}");
    let task = r.f.projection(run).tasks[1].id.clone();
    let (first, actor, endpoint, core) = c4_reserve_task(&r.f, run, &task);
    history_turn(&r.f, &first, &actor, &endpoint, 1, true);
    let specialist = C4Mcp::new(&r.f, run, &task);
    assert!(
        specialist
            .client
            .peer_info()
            .unwrap()
            .instructions
            .as_ref()
            .unwrap()
            .starts_with(instructions)
    );
    let effect = recut_exposure(250);
    edit_recut_exposure(&r, &specialist, &core, &baseline, &effect);
    let result = c5_fix10_freeze(&specialist, &task);
    specialist.accepted(
        "publish_result",
        OrchestrationCommand::PublishResult(Box::new(PublishResult {
            task: task.clone(),
            result,
        })),
    );
    let result = r.f.projection(run).results.last().unwrap().clone();
    let merge = director.control(OrchestrationCommand::MergeTask(MergeTask {
        task: task.clone(),
        target: r.task.brief.scope.base.clone(),
        result,
    }));
    assert_eq!(recut_proposal(&r.f, run), None);
    let merged = director.invoke("merge_task", merge.clone());
    assert_eq!(merged.is_error, Some(false), "{merged:?}");
    let again = director.invoke("merge_task", merge);
    assert_eq!(again.is_error, Some(false), "{again:?}");
    assert_eq!(merged.structured_content, again.structured_content);
    let base = &r.task.brief.scope.base;
    let expected_proposal = ExposureProposal {
        baseline: base.clone(),
        result: recut_session(&r.f, |owner| owner.candidate_binding(&base.branch).unwrap()),
        clip: r.close,
        frame: 30,
        exposure_milli_stops: 250,
    };
    let proposal = recut_proposal(&r.f, run).unwrap();
    assert_eq!(proposal, expected_proposal);
    // A lost assignment reply still reconciles, but a fresh assignment cannot
    // carry the same offer to the new candidate head.
    let occupied = recut_session(&r.f, |owner| {
        use kinewright_project::operation_history::Role::Ordinary;
        let lease = owner.core().history_pool().workspace(Ordinary).unwrap();
        assert!(
            owner
                .resolve_feedback(
                    &kinewright_project::studio_records::ResolveFeedback {
                        comment_revision_ref: r.lift.0.clone(),
                        candidate_checkpoint_ref: r.task.brief.scope.base.checkpoint.clone(),
                        beat_map_ref: None,
                    },
                    None,
                )
                .is_err()
        );
        lease
    });
    let busy =
        r.f.editor
            .request(HostCommand::ReadExposureProposal { run: run.clone() })
            .unwrap();
    assert_eq!(busy.error.unwrap().code, "history_backpressure");
    assert!(busy.exposure_proposal.is_none());
    let poll = ok(
        r.f.editor
            .request(HostCommand::ObserveRun {
                run: run.clone(),
                after_sequence: 0,
            })
            .unwrap(),
        "RECUT_POLL",
    );
    assert!(poll.run_view.is_some());
    assert!(
        serde_json::to_value(poll)
            .unwrap()
            .get("exposure_proposal")
            .is_none()
    );
    let mut changed = assign.clone();
    let mut revised = child.clone();
    revised.assignment = revised.plan.clone();
    changed["command"] = serde_json::to_value(assignment(revised)).unwrap();
    assert_eq!(director.invoke("assign_task", changed).is_error, Some(true));
    let retry = director.invoke("assign_task", assign);
    drop(occupied);
    assert_eq!(retry.is_error, Some(false), "{retry:?}");
    assert_eq!(retry.structured_content, accepted.structured_content);
    let denied = director.invoke("assign_task", director.control(assignment(child)));
    assert_eq!(denied.is_error, Some(true), "{denied:?}");
    assert_eq!(r.f.projection(run).tasks.len(), 2);
    assert_eq!(recut_document(&r.f), baseline);
    assert_eq!(recut_proposal(&r.f, run).as_ref(), Some(&proposal));
    let (before, after) = recut_merged_documents(&r, &proposal);
    assert_eq!(before, baseline);
    let mut expected = baseline.clone();
    let close = expected.tracks[0]
        .clips
        .iter_mut()
        .find(|c| c.id == r.close)
        .unwrap();
    close.effects.push(effect);
    assert_eq!(after, expected);
    check_recut_render(&r, before, after);
}

fn edit_recut_exposure(
    r: &RecutNotes,
    specialist: &C4Mcp,
    core: &Core,
    baseline: &Document,
    effect: &kinewright_core::Effect,
) {
    use kinewright_core::Effect;
    use serde_json::json;
    let revision = grant_test_revision(core);
    let prepare = |clip, effect: &Effect| {
        specialist.raw(
            "prepare_edit_plan",
            json!({
                "expected_revision": revision,
                "operations": [{"op":"add_effect", "clip":clip, "effect":effect}]
            }),
        )
    };
    let mut wheels = effect.clone();
    wheels.name = "color_wheels".into();
    wheels.parameters.clear();
    for refused in [prepare(r.opening, effect), prepare(r.close, &wheels)] {
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert_eq!(grant_test_revision(core), revision);
    }
    let prepared = prepare(r.close, effect);
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = specialist.raw(
        "commit_edit_plan",
        json!({
            "expected_revision": revision, "plan_id": prepared.structured_content.unwrap()["plan_id"]
        }),
    );
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    let edited = core.export_history().unwrap();
    for (tool, expected) in [
        ("undo_task_edit", baseline),
        ("redo_task_edit", edited.history().document.as_ref()),
    ] {
        let result =
            specialist.invoke(tool, json!({"expected_revision":grant_test_revision(core)}));
        assert_eq!(result.is_error, Some(false), "{result:?}");
        assert_eq!(
            core.export_history().unwrap().history().document.as_ref(),
            expected
        );
    }
}

fn recut_merged_documents(r: &RecutNotes, proposal: &ExposureProposal) -> (Document, Document) {
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let owner = host.owner().unwrap();
    let store = owner.store().unwrap();
    let read = |binding: &kinewright_project::editing_session::BranchBinding| {
        let checkpoint = store
            .read_record::<kinewright_project::bundle_records::BranchCheckpoint>(
                &binding.checkpoint,
            )
            .unwrap();
        assert_eq!(checkpoint.branch_id, binding.branch);
        assert_eq!(checkpoint.head_id, binding.head);
        assert_eq!(checkpoint.input_manifest_ref, r.task.brief.inputs);
        assert_eq!(checkpoint.document_ref.sha256, binding.document_hash);
        (*store
            .read_record::<Document>(&checkpoint.document_ref)
            .unwrap())
        .clone()
    };
    (read(&proposal.baseline), read(&proposal.result))
}

fn check_recut_render(r: &RecutNotes, before: Document, after: Document) {
    use kinewright_core::{Analysis, ReviewFormat, TimeCode};
    use std::sync::Arc;
    let context = recut_session(&r.f, |owner| {
        Arc::new(owner.frozen_context(&r.version).unwrap())
    });
    let inputs = context.playback_inputs().unwrap();
    let engine = Arc::new(
        kinewright_media::FfmpegMediaEngine::new_with_paced_test_audio(
            kinewright_media::GpuContext::headless(true).unwrap(),
            r.f.temp.path("grade-control-data"),
        )
        .unwrap(),
    );
    let render = |document: Document| {
        let doc = Arc::new(document);
        let media = engine.certified_media_for_document(Arc::clone(&inputs), Arc::clone(&doc));
        let picture = |frame| {
            media
                .thumbnail_for_document(Arc::clone(&doc), TimeCode(frame), 320)
                .unwrap()
        };
        let opening = picture(14);
        let close = picture(30);
        let audio = media
            .review_range(
                Arc::clone(&doc),
                TimeCode(0)..TimeCode(40),
                ReviewFormat::FramesAndAudio,
            )
            .unwrap();
        assert_eq!(audio.sample_frames, 80_000);
        assert_eq!(audio.bytes.len(), 44 + 80_000 * 4);
        assert!(
            audio.bytes[44..]
                .as_chunks::<8_000>()
                .0
                .iter()
                .all(|f| f.iter().any(|&x| x != 0))
        );
        (opening, close, audio.bytes)
    };
    let (opening_a, close_a, wav_a) = render(before);
    let (opening_b, close_b, wav_b) = render(after);
    let rgb = |pic: &kinewright_core::RgbaImage| {
        let at = ((pic.width * (pic.height / 2) + pic.width / 2) * 4) as usize;
        [pic.pixels[at], pic.pixels[at + 1], pic.pixels[at + 2]]
    };
    assert_eq!(opening_a, opening_b);
    assert!(rgb(&close_a).iter().zip(rgb(&close_b)).all(|(&a, b)| a < b));
    assert_eq!(wav_a, wav_b);
}

#[test]
fn recut_note_drops_the_offer_before_dropping_the_location() {
    use crate::job_guardian::protocol::INPUT_BYTES;
    let r = recut_notes();
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let render = |size| {
        host.codex_prompt(
            Some(&r.identity),
            &r.task,
            &vec![b'x'; size],
            &te12_fixed_context(),
        )
        .unwrap()
    };
    let mut offer = r.prompt["data"]["notes"][0]["target"].clone();
    let expected = offer
        .as_object_mut()
        .unwrap()
        .remove("exposure_scope")
        .unwrap();
    let room = INPUT_BYTES - render(0).len();
    let exact = render(room);
    assert_eq!(exact.len(), INPUT_BYTES);
    let prompt: serde_json::Value = serde_json::from_slice(&exact).unwrap();
    assert_eq!(
        prompt["data"]["notes"][0]["target"]["exposure_scope"],
        expected
    );
    let smaller = render(room + 1);
    assert!(smaller.len() < INPUT_BYTES);
    let prompt: serde_json::Value = serde_json::from_slice(&smaller).unwrap();
    assert_eq!(prompt["data"]["notes"][0]["target"], offer);
}

#[test]
fn recut_note_exposure_retries_after_history_contention() {
    use super::super::task_preparation::{
        PreparationKind, PreparationRefusal, preparation_refusal,
    };
    use kinewright_project::operation_history::Role::Ordinary;
    let r = recut_notes_before_revise(Recut::Exposure, |f, request| {
        let sessions = || recut_session(f, |owner| owner.durable_sessions().len());
        let count = sessions();
        let busy = recut_session(f, |owner| {
            owner.core().history_pool().workspace(Ordinary).unwrap()
        });
        let first = revise(f, &f.editor, request);
        drop(busy);
        assert_eq!(first.error.unwrap().code, "history_backpressure");
        assert_eq!(sessions(), count);
        assert!(consumed(f, &request.batch_id).is_none());
        assert_eq!(run_count(f), 0);
    });
    let run = &r.identity.run;
    let director = C4Mcp::new(&r.f, run, &r.task.id);
    let assign = OrchestrationCommand::AssignTask(Box::new(AssignTask {
        run: run.clone(),
        parent: r.task.id.clone(),
        brief: recut_colour_brief(&r),
    }));
    let pool = recut_session(&r.f, |owner| owner.core().history_pool().clone());
    let busy = pool.workspace(Ordinary).unwrap();
    let denied = director.invoke("assign_task", director.control(assign.clone()));
    drop(busy);
    assert_eq!(denied.is_error, Some(true));
    assert!(
        denied.content[0]
            .as_text()
            .unwrap()
            .text
            .starts_with("history_backpressure:"),
        "{denied:?}"
    );
    assert_eq!(r.f.projection(run).tasks.len(), 1);
    let retry = director.invoke("assign_task", director.control(assign));
    assert_eq!(retry.is_error, Some(false), "{retry:?}");
    let task = r.f.projection(run).tasks[1].id.clone();

    let producer = r.f.producer_client(run);
    let id = c4_stage_attempt(&r.f, run, &task, &producer);
    let host = r.f.host.owner.upgrade().unwrap();
    let mut host = host.lock().unwrap();
    let mut prepare = || {
        host.prepare_task_endpoint(
            &producer.bootstrap.auth,
            run,
            &task,
            &id.attempt,
            Duration::from_secs(300),
        )
    };
    let busy = pool.workspace(Ordinary).unwrap();
    let error = prepare().err().expect("blocked history read");
    drop(busy);
    assert!(
        matches!(&error, HostError::Refused(reason) if reason.code == "history_backpressure"),
        "{error:?}"
    );
    let refusal = preparation_refusal(error);
    prepare().unwrap();
    assert_eq!(
        refusal
            .get_ref()
            .unwrap()
            .downcast_ref::<PreparationRefusal>()
            .unwrap()
            .kind,
        PreparationKind::Retry,
    );
}

fn recut_merge_trim(r: &RecutNotes, director: &C4Mcp) {
    let run = &r.identity.run;
    let task = b20_assign(&r.f, run, &r.identity, director, Role::Editor);
    let (attempt, core, editor) = b20_start(&r.f, run, &task);
    b20_edit(
        &editor,
        &core,
        &serde_json::json!([{"op":"trim_clip","clip":r.close,"new_source":{"start":0,"end":12}}]),
    );
    let (reference, result) = b20_publish(&r.f, run, &task, &editor);
    b20_retire(&r.f, run, &attempt);
    let merged = b20_merge(director, &task, &reference, &result);
    assert_eq!(merged.is_error, Some(false), "{merged:?}");
}

#[test]
fn recut_note_ordinary_merge_has_no_exposure_proposal() {
    let mut r = recut_notes_for(Recut::Exposure);
    r.f.brief = r.task.brief.clone();
    let run = &r.identity.run;
    let director = C4Mcp::new(&r.f, run, &r.task.id);
    recut_merge_trim(&r, &director);
    assert_eq!(recut_proposal(&r.f, run), None);
}

#[test]
fn recut_note_darkening_survives_later_trim_and_writer_restart() {
    let mut r = recut_notes_for(Recut::Exposure);
    let other = std::mem::replace(&mut r.f.brief, r.task.brief.clone());
    let run = &r.identity.run;
    let manual = recut_document(&r.f);
    let director = C4Mcp::new(&r.f, run, &r.task.id);
    let producer = r.f.producer(run);
    let (auth, parent_endpoint) =
        r.f.host
            .owner
            .upgrade()
            .unwrap()
            .lock()
            .unwrap()
            .prepare_task_endpoint(
                &producer,
                run,
                &r.task.id,
                &r.identity.attempt,
                Duration::from_secs(300),
            )
            .unwrap();
    let actor =
        HostClient::connect(r.f.host.endpoint.clone(), auth, r.f.host.roots.clone()).unwrap();
    history_turn(&r.f, &r.identity, &actor, &parent_endpoint, 1, true);
    director.accepted(
        "assign_task",
        OrchestrationCommand::AssignTask(Box::new(AssignTask {
            run: run.clone(),
            parent: r.task.id.clone(),
            brief: recut_colour_brief(&r),
        })),
    );
    let task = r.f.projection(run).tasks[1].id.clone();
    let (attempt, core, colour) = b20_start(&r.f, run, &task);
    b20_edit(
        &colour,
        &core,
        &serde_json::json!([{"op":"add_effect","clip":r.close,"effect":recut_exposure(-375)}]),
    );
    let (reference, result) = b20_publish(&r.f, run, &task, &colour);
    b20_retire(&r.f, run, &attempt);
    let merged = b20_merge(&director, &task, &reference, &result);
    assert_eq!(merged.is_error, Some(false), "{merged:?}");
    drop((core, colour));
    let base = &r.task.brief.scope.base;
    let current =
        |f: &Fixture| recut_session(f, |owner| owner.candidate_binding(&base.branch).unwrap());
    let expected = ExposureProposal {
        baseline: base.clone(),
        result: current(&r.f),
        clip: r.close,
        frame: 30,
        exposure_milli_stops: -375,
    };
    for client in [
        r.f.actor(AttachmentRole::Viewer, "reviewer"),
        r.f.actor(AttachmentRole::Producer, "publisher"),
        r.f.producer_client(run),
    ] {
        let denied = client
            .request(HostCommand::ReadExposureProposal { run: run.clone() })
            .unwrap();
        assert_eq!(denied.error.unwrap().code, "role_refused");
        assert!(denied.exposure_proposal.is_none());
    }
    assert_eq!(recut_proposal(&r.f, run).as_ref(), Some(&expected));
    let pending = ok(recut_save_versions(&r.f.editor, run), "RECUT_PENDING");
    assert!(pending.exposure_versions.is_none() && pending.versions.is_empty());
    recut_merge_trim(&r, &director);
    recut_finish(&r, director);
    assert_ne!(current(&r.f), expected.result);
    assert_eq!(recut_proposal(&r.f, run).as_ref(), Some(&expected));
    assert_eq!(recut_document(&r.f), manual);
    let claim = r.f.temp.path("fixture-machine");
    let reopened = c4_restart(r.f, &claim);
    assert_eq!(recut_proposal(&reopened, run).as_ref(), Some(&expected));
    retire_recut_merge(&reopened, run, &task);
    assert_eq!(recut_proposal(&reopened, run).as_ref(), Some(&expected));
    recut_require_both_slots(&reopened, run, &expected);
    let mut reopened = c4_restart(reopened, &claim);
    // A separate run on the fixture's original candidate has spent its budget.
    reopened.brief = other;
    reopened.start();
    recut_session(&reopened, |owner| {
        owner.store().unwrap().exhaust_run_budget_probe();
    });
    let later = current(&reopened);
    let saved = recut_check_versions(&reopened, run, &expected);
    assert_eq!(current(&reopened), later);
    // A later publication must not change which pair a lost reply returns.
    let reopened = c4_restart(reopened, &claim);
    let other = s5_review_version(&reopened.host);
    assert_ne!(other, saved.after);
    let reopened = c4_restart(reopened, &claim);
    let generation = recut_session(&reopened, |owner| owner.metadata_generation().unwrap());
    let replay = ok(
        recut_save_versions(&reopened.editor, run),
        "RECUT_LOST_REPLY",
    );
    assert_eq!(replay.exposure_versions, Some(saved));
    assert_eq!(replay.versions.last(), Some(&other));
    assert_eq!(
        recut_session(&reopened, |owner| owner.metadata_generation().unwrap()),
        generation
    );
    assert_eq!(current(&reopened), later);
    assert_eq!(recut_document(&reopened), manual);
}

fn retire_recut_merge(f: &Fixture, run: &RunId, task: &TaskId) {
    let state = f.projection(run);
    let host = f.host.owner.upgrade().unwrap();
    let mut host = host.lock().unwrap();
    let envelope = host
        .saved_task_history(&state, task)
        .unwrap()
        .unwrap()
        .merge_envelope
        .unwrap();
    let issuer = &envelope.id.issuer;
    let owner = host.owner_mut().unwrap();
    let core = owner.core().clone();
    let inputs = owner.current_inputs_ref().clone();
    let bundle = owner
        .review_source_bundle_mut(&envelope.project_id)
        .unwrap();
    let through = bundle.metadata_issuer_sequence(issuer).unwrap() - 1;
    bundle
        .acknowledge_issuer(issuer, through, &core, &inputs)
        .unwrap();
    bundle.retire_issuer(issuer, false, &core, &inputs).unwrap();
    assert!(matches!(
        owner.command_receipt(&envelope).unwrap(),
        kinewright_project::receipts::ReceiptLookup::Retired(_)
    ));
}

fn recut_finish(r: &RecutNotes, director: C4Mcp) {
    let run = &r.identity.run;
    te13_owner_command(
        &r.f,
        run,
        OrchestrationCommand::OfferDeliveries(r.task.id.clone(), r.identity.attempt.clone()),
    );
    for delivery in r.f.projection(run).deliveries {
        director.accepted(
            "observe_delivery",
            OrchestrationCommand::ObserveDelivery(delivery.id),
        );
    }
    let finished = director.wire(
        "finish_task",
        te13_control(&director, &r.task.id, &te13_core(&r.f, run, &r.task.id)),
    );
    assert_eq!(finished.is_error, Some(false), "{finished:?}");
    drop(director);
    s6c3_retire_attempts(&r.f, run, "RECUT_READY");
    // Stand in for the provider closing the run after the Director finishes.
    let mut completed = r.f.projection(run);
    assert_eq!(completed.cleanup, RunCleanup::Settled);
    assert!(matches!(completed.tasks[0].state, TaskState::Terminal(_)));
    completed.outcome = RunOutcome::Ready;
    completed.phase = RunPhase::Finished;
    completed.wait = RunWait::None;
    for effect in &mut completed.effects {
        effect.state = EffectState::Settled;
    }
    assert!(completed.requests.is_empty());
    publish_projection(&r.f, &r.f.producer_client(run), run, completed, None);
}

fn recut_save_versions(client: &HostClient, run: &RunId) -> HostReply {
    client
        .request(HostCommand::SaveExposureVersions { run: run.clone() })
        .unwrap()
}

fn recut_check_versions(f: &Fixture, run: &RunId, proposal: &ExposureProposal) -> ExposureVersions {
    let generation = || recut_session(f, |owner| owner.metadata_generation().unwrap());
    let versions = || recut_session(f, |owner| owner.studio_versions().unwrap());
    let first = versions();
    let state = f.projection(run);
    let read_only = f.editor.with_roots(SessionRoots {
        read: f.host.roots.read.clone(),
        write: vec![],
    });
    for (client, reason) in [
        (f.actor(AttachmentRole::Viewer, "viewer"), "role_refused"),
        (
            f.actor(AttachmentRole::Producer, "publisher"),
            "role_refused",
        ),
        (read_only, "root_refused"),
    ] {
        let refused = recut_save_versions(&client, run);
        assert_eq!(refused.error.unwrap().code, reason);
        assert!(refused.exposure_versions.is_none());
    }
    assert_eq!(versions(), first);
    let start = generation();
    let fault = |point| {
        io_observer::fail_nth(point, 1, || {
            call(
                f,
                &f.editor,
                HostCommand::SaveExposureVersions { run: run.clone() },
                0,
            )
        })
    };
    let failed = fault("root_before_publish");
    assert!(failed.error.unwrap().message.contains("injected"));
    assert_eq!(generation(), start);
    assert_eq!(versions(), first);
    // An uncertain rename leaves the old root. The next try replaces it but
    // loses confirmation at directory sync. Neither retry restarts the writer.
    for point in ["root_rename_io", "root_parent_sync"] {
        let failed = fault(point);
        assert_eq!(failed.error.unwrap().code, "durability_unknown", "{point}");
        assert!(failed.exposure_versions.is_none() && failed.versions.is_empty());
    }
    let reply = ok(recut_save_versions(&f.editor, run), "RECUT_SAVE_PAIR");
    assert_eq!(reply.versions, versions());
    let saved = reply
        .exposure_versions
        .expect("verified pair on a finished run");
    assert_eq!(generation(), start + 1);
    assert_eq!(saved.frame, 30);
    assert_eq!(saved.after_number, saved.before_number + 1);
    assert_eq!(
        versions(),
        [first, vec![saved.before.clone(), saved.after.clone()]].concat()
    );
    recut_session(f, |owner| {
        for (key, number, binding, parent) in [
            (&saved.before, saved.before_number, &proposal.baseline, None),
            (
                &saved.after,
                saved.after_number,
                &proposal.result,
                Some(saved.before.version.clone()),
            ),
        ] {
            let version = owner.read_snapshot(key).unwrap().descriptor;
            assert_eq!(version.number, number);
            assert_eq!(version.checkpoint_ref, binding.checkpoint);
            assert_eq!(version.key.head, binding.head);
            assert_eq!(version.key.document_hash, binding.document_hash);
            assert_eq!(version.parent_version, parent);
            assert_eq!(
                version.run_provenance.as_ref().unwrap().as_str(),
                run.0.as_str()
            );
            assert!(version.audit_ref.is_none() && version.revision_refs.is_empty());
        }
    });
    assert_eq!(state, f.projection(run));
    saved
}
fn recut_require_both_slots(f: &Fixture, run: &RunId, proposal: &ExposureProposal) {
    let first = recut_session(f, |owner| {
        // An ordinary publisher cannot name this older head even with the run ID.
        let issuer = owner.reuse_metadata_issuer_for("old-head").unwrap();
        let envelope = owner
            .metadata_envelope(CommandId {
                sequence: owner.metadata_issuer_sequence(&issuer).unwrap(),
                issuer,
            })
            .unwrap();
        let update = MetadataUpdate {
            expected_root_generation: owner.metadata_generation().unwrap(),
            change: MetadataChange::PublishSnapshot(PublishSnapshot {
                version: VersionId::fresh().unwrap(),
                expected_head: proposal.result.head.clone(),
                checkpoint_ref: proposal.result.checkpoint.clone(),
                parent_version: None,
                run_provenance: Some(serde_json::from_value(serde_json::json!(run)).unwrap()),
                revision_refs: vec![],
            }),
        };
        assert!(matches!(
            owner.metadata_command(
                &envelope,
                kinewright_project::studio_records::MetadataScope::Snapshot,
                &update
            ),
            Err(kinewright_project::bundle::BundleError::HistoryChanged)
        ));
        let versions = owner.studio_versions().unwrap();
        let project = versions[0].project.clone();
        let bundle = owner.review_source_bundle_mut(&project).unwrap();
        let mut limits = bundle.store().limits().clone();
        limits.versions = versions.len() as u64 + 1;
        bundle.restrict_limits_probe(limits).unwrap();
        versions
    });
    let failure = recut_save_versions(&f.editor, run).error.unwrap();
    assert_eq!(failure.code, "storage_backpressure", "{failure:?}");
    assert!(failure.message.contains("Studio versions"), "{failure:?}");
    assert_eq!(
        first,
        recut_session(f, |owner| owner.studio_versions().unwrap())
    );
}
