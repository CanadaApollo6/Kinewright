fn recut_exposure(value: i64) -> kinewright_core::Effect {
    use kinewright_core::{Effect, EffectId, ParamValue};
    Effect {
        id: EffectId(1),
        name: "primary_correction".into(),
        parameters: [("exposure_milli_stops".into(), ParamValue::Integer(value))].into(),
        keyframes: Default::default(),
        enabled: true,
        enabled_curve: None,
    }
}
#[test]
fn recut_note_only_the_selected_use_can_receive_a_static_exposure_adjustment() {
    use kinewright_core::Effect;
    use serde_json::json;
    let mut r = recut_notes_for(Recut::Exposure);
    // history_turn uses the fixture's default head. ReviseCut forked a new candidate.
    r.f.brief = r.task.brief.clone();
    let run = &r.identity.run;
    let director = C4Mcp::new(&r.f, run, &r.task.id);
    let baseline = recut_document(&r.f);
    assert_eq!(baseline.clip(r.opening).unwrap().effects.len(), 1);
    assert!(baseline.clip(r.close).unwrap().effects.is_empty());
    let mut child = r.task.brief.clone();
    child.role = Role::Colour;
    child.scope =
        serde_json::from_value(r.prompt["data"]["notes"][0]["target"]["exposure_scope"].clone())
            .unwrap();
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
    for rejected in [wrong, editor, wider] {
        let denied = director.invoke("assign_task", director.control(assignment(rejected)));
        assert_eq!(denied.is_error, Some(true), "{denied:?}");
        assert_eq!(r.f.projection(run).tasks.len(), 1);
    }
    director.accepted("assign_task", assignment(child));
    let task = r.f.projection(run).tasks[1].id.clone();
    let (first, actor, endpoint, core) = c4_reserve_task(&r.f, run, &task);
    history_turn(&r.f, &first, &actor, &endpoint, 1, true);
    let specialist = C4Mcp::new(&r.f, run, &task);
    let effect = recut_exposure(250);
    let revision = grant_test_revision(&core);
    let prepare = |clip, effect: &Effect| {
        specialist.raw("prepare_edit_plan", json!({
        "expected_revision": revision, "operations":[{"op":"add_effect", "clip":clip, "effect":effect}]
    }))
    };
    let mut wheels = effect.clone();
    wheels.name = "color_wheels".into();
    wheels.parameters.clear();
    for refused in [prepare(r.opening, &effect), prepare(r.close, &wheels)] {
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert_eq!(grant_test_revision(&core), revision);
    }
    let prepared = prepare(r.close, &effect);
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = specialist.raw("commit_edit_plan", json!({
        "expected_revision": revision, "plan_id": prepared.structured_content.unwrap()["plan_id"]
    }));
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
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
    let merged = director.invoke("merge_task", merge.clone());
    assert_eq!(merged.is_error, Some(false), "{merged:?}");
    let again = director.invoke("merge_task", merge);
    assert_eq!(again.is_error, Some(false), "{again:?}");
    assert_eq!(merged.structured_content, again.structured_content);
    assert_eq!(recut_document(&r.f), baseline);
    let state = r.f.projection(run);
    let host = r.f.host.owner.upgrade().unwrap();
    let host = host.lock().unwrap();
    let chain = host.run_candidate_bases(&state).unwrap();
    let [start, end] = chain.as_slice() else {
        panic!("expected exactly one acknowledged candidate merge");
    };
    assert_eq!(start, &r.task.brief.scope.base);
    let owner = host.owner().unwrap();
    assert_eq!(owner.candidate_binding(&start.branch).unwrap(), *end);
    let store = owner.store().unwrap();
    let read = |binding: &kinewright_project::editing_session::BranchBinding| {
        let checkpoint = store
            .read_record::<kinewright_project::bundle_records::BranchCheckpoint>(
                &binding.checkpoint,
            )
            .unwrap();
        assert_eq!(checkpoint.head_id, binding.head);
        assert_eq!(checkpoint.document_ref.sha256, binding.document_hash);
        (*store
            .read_record::<Document>(&checkpoint.document_ref)
            .unwrap())
        .clone()
    };
    let before = read(start);
    let after = read(end);
    drop(host);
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
                .chunks_exact(8_000)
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
    assert!(opening_a == opening_b);
    assert!(rgb(&close_a).iter().zip(rgb(&close_b)).all(|(&a, b)| a < b));
    assert!(wav_a == wav_b);
}
