use super::*;
use kinewright_core::{AudioEdit, ExportCancellation, MediaError, Operation, SpectralCorrection};
use kinewright_media::SessionMedia;
use std::{ops::Range, path::Path};

fn visible(ui: &mut Inspector, label: &str) -> bool {
    texts(&ui.frame(vec![])).iter().any(|row| row.0 == label)
}

fn save(ui: &mut Inspector) {
    ui.app
        .write_project(&ui.root.path("edit.kinewright"))
        .unwrap();
}

#[test]
fn isolation_is_opt_in_and_needs_a_saved_project_and_configured_model() {
    let mut ui = Inspector::new(paged_recording);
    let before = ui.doc().clone();
    assert!(!visible(&mut ui, "Render"));
    ui.click("Voice isolation");
    assert!(visible(&mut ui, "Save the project first."));
    save(&mut ui);
    assert!(visible(&mut ui, "Voice model unavailable."));
    ui.app.sample_editor.voice_model = Some("deep-filter".into());
    assert!(visible(&mut ui, "Voice model unavailable."));
    assert!(!visible(&mut ui, "Render"));
    assert_eq!(ui.doc(), &before);
}

fn synthetic(
    media: &SessionMedia,
    asset: &MediaAsset,
    frames: Range<u64>,
    model: &Path,
    mix: u8,
    cancel: &ExportCancellation,
) -> Result<Vec<f32>, MediaError> {
    assert_eq!(asset.id, AssetId(1));
    assert!(model.ends_with("deep-filter"));
    assert_eq!(mix, 50);
    assert!(!cancel.is_cancelled());
    media.verify_sample_source(asset, cancel)?;
    Ok(vec![
        0.25;
        2 * usize::try_from(frames.end - frames.start).unwrap()
    ])
}

fn saved() -> Inspector {
    let mut ui = Inspector::new(paged_recording);
    save(&mut ui);
    ui.app.sample_editor.voice_model = Some(ui.root.path("deep-filter"));
    ui.app.sample_editor.voice_render = Some(synthetic);
    ui.finish_worker();
    ui.finish_worker();
    ui
}

fn render(ui: &mut Inspector) {
    ui.click("Voice isolation");
    ui.click("Render");
    assert!(visible(ui, "Apply take"), "{:?}", texts(&ui.frame(vec![])));
}

#[test]
fn apply_replaces_only_the_exact_cut_and_undo_removes_the_new_asset() {
    let mut ui = saved();
    ui.enter("sample_in", "4001");
    ui.enter("sample_out", "53000");
    ui.click("Trim");
    ui.click("1 →");
    ui.enter("sample_fade_in", "103");
    ui.click("Set fades");
    ui.app.sample_editor.voice_render = Some(|media, asset, frames, model, mix, cancel| {
        assert_eq!(frames, 4001..53000);
        synthetic(media, asset, frames, model, mix, cancel)
    });
    let before = ui.doc().clone();
    let old = ui.audio(0).clone();
    let revision = ui.app.focused().revision;
    render(&mut ui);
    assert_eq!(ui.doc(), &before);
    assert_eq!(ui.app.focused().revision, revision);

    ui.click("Apply take");
    let after = ui.doc().clone();
    assert_eq!(
        ui.app.focused().revision.0,
        revision.0 + 1,
        "{}",
        ui.app.status
    );
    assert_eq!(after.tracks[0], before.tracks[0]);
    assert_eq!(after.media_pool.len(), 2);
    assert_eq!(after.media_pool[0], before.media_pool[0]);
    assert_eq!(after.clip(AUDIO).unwrap().asset, AssetId(2));
    assert_eq!(after.clip(AUDIO).unwrap().link, Some(LinkId(1)));
    assert_eq!(ui.audio(0).source, 0..48_999);
    assert_eq!(ui.audio(0).decoded_frames, 48_999);
    assert_eq!(ui.audio(0).project(), old.project());
    assert_eq!(ui.audio(0).envelope(), old.envelope());
    let take = &after.media_pool[1];
    assert_ne!(take.path, before.media_pool[0].path);
    for asset in &after.media_pool {
        assert_eq!(
            kinewright_media::source_fingerprint(&asset.path).unwrap(),
            asset.source_fingerprint
        );
    }
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc(), &before);
    ui.app.redo();
    ui.settle();
    assert_eq!(ui.doc(), &after);
}

#[test]
fn a_voice_take_finishing_after_save_as_releases_the_old_claim() {
    let mut ui = saved();
    render(&mut ui);
    let first = ui
        .app
        .focused()
        .recovery
        .writer()
        .unwrap()
        .discovery
        .clone();
    let hold = ui.app.focused().legacy_media().unwrap().hold_work();
    ui.start_click("Apply take");
    hold.wait(1);
    ui.app
        .write_project(&ui.root.path("copy.kinewright"))
        .unwrap();
    let current = ui
        .app
        .focused()
        .recovery
        .writer()
        .unwrap()
        .discovery
        .clone();
    assert_ne!(first, current);
    assert!(first.is_file());
    drop(hold);
    ui.finish_worker();
    ui.finish_worker();
    assert_eq!(ui.doc().media_pool.len(), 1);
    assert!(current.is_file());
    assert!(!first.exists(), "late voice work left a false reclaim");
}

#[test]
fn late_storage_cannot_replace_a_different_or_unavailable_cut() {
    for change in [
        "selection",
        "revision",
        "document",
        "session",
        "authority",
        "comparison",
        "path",
        "model",
        "cancel",
    ] {
        let mut ui = saved();
        render(&mut ui);
        let hold =
            (change == "cancel").then(|| ui.app.focused().legacy_media().unwrap().hold_work());
        ui.start_click("Apply take");
        if let Some(hold) = &hold {
            hold.wait(1);
        } else {
            drop(std::mem::take(&mut ui.app.media_workers));
        }
        match change {
            "selection" => ui.app.focused_mut().selected_clip = Some(AUDIO),
            "revision" => {
                ui.app
                    .send_operations(vec![super::super::clip_audio_operation(AUDIO, -40, 0, 0)]);
                ui.settle();
            }
            "document" => ui.app.focused_mut().document = Arc::new(ui.doc().clone()),
            "session" => ui.app.focused_mut().id += 1,
            "authority" => ui.app.focused().source_admission.revoke_legacy_media(),
            "comparison" => ui.app.branch_review_generation += 1,
            "path" => ui.app.focused_mut().project_path = Some(ui.root.path("other.kinewright")),
            "model" => ui.app.sample_editor.voice_model = Some(ui.root.path("other")),
            "cancel" => ui.start_click("Cancel"),
            _ => unreachable!(),
        }
        drop(hold);
        ui.finish_worker();
        ui.finish_worker();
        assert_eq!(ui.doc().media_pool.len(), 1, "{change}");
        assert_eq!(ui.doc().clip(AUDIO).unwrap().asset, AssetId(1), "{change}");
    }
}

#[test]
fn missing_executable_can_be_retried_and_loop_discards_the_render() {
    let mut ui = saved();
    ui.app.sample_editor.voice_render = None;
    ui.click("Voice isolation");
    ui.click("Render");
    ui.finish_worker();
    assert!(visible(&mut ui, "Retry"));
    ui.app.sample_editor.voice_render = Some(synthetic);
    ui.click("Retry");
    assert!(visible(&mut ui, "Apply take"));
    ui.click("Loop");
    assert!(ui.app.edit_loop.is_some(), "{}", ui.app.status);
    ui.click("Stop loop");
    assert!(!visible(&mut ui, "Apply take"));
    assert_eq!(ui.doc().media_pool.len(), 1);
}

#[test]
fn short_cuts_and_bypassed_repairs_cannot_render() {
    for init in [converted as fn(&mut Document), |doc| {
        paged_recording(doc);
        Operation::EditSampleAudio {
            clip: AUDIO,
            edit: AudioEdit::SpectralRepair {
                repair: Some(SpectralCorrection {
                    frames: 16_000..40_000,
                    band_hz: 1000..1500,
                    attenuation_tenth_db: 120,
                    enabled: false,
                }),
            },
        }
        .apply(doc)
        .unwrap();
    }] {
        let mut ui = Inspector::new(init);
        save(&mut ui);
        ui.app.sample_editor.voice_model = Some(ui.root.path("deep-filter"));
        ui.finish_worker();
        ui.finish_worker();
        ui.click("Voice isolation");
        assert!(!visible(&mut ui, "Render"));
        assert_eq!(ui.doc().media_pool.len(), 1);
    }
}

#[test]
fn changing_mix_discards_the_result_and_the_next_render_uses_the_new_mix() {
    let mut ui = saved();
    render(&mut ui);
    let start = ui.rect("voice_mix").center();
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    let end = start + egui::vec2(90., -150.);
    ui.frame(vec![Event::PointerMoved(start), button(start, true)]);
    ui.frame(vec![Event::PointerMoved(end)]);
    ui.frame(vec![button(end, false)]);
    assert!(!visible(&mut ui, "Apply take"));
    ui.app.sample_editor.voice_render = Some(|_, _, frames, _, mix, _| {
        assert_eq!(mix, 100);
        Ok(vec![
            0.;
            usize::try_from(2 * (frames.end - frames.start))
                .unwrap()
        ])
    });
    ui.click("Render");
    assert!(visible(&mut ui, "Apply take"));
    ui.click("Discard");
    assert!(visible(&mut ui, "Render"));
    assert_eq!(ui.doc().media_pool.len(), 1);
}

#[test]
fn changing_the_recording_after_render_invalidates_apply() {
    let mut ui = saved();
    render(&mut ui);
    let before = ui.doc().clone();
    let hold = ui.app.focused().legacy_media().unwrap().hold_work();
    ui.start_click("Apply take");
    hold.wait(1);
    ui.replace_wav(57_023);
    drop(hold);
    ui.finish_worker();
    ui.assert_changed();
    assert_eq!(ui.doc(), &before);
}

#[test]
fn shot_take_adds_the_asset_to_the_project_and_edits_only_the_open_shot() {
    let mut ui = saved();
    ui.app.make_composite_shot();
    ui.settle();
    let shot = ui.app.focused().document.composites[0].id;
    ui.app.open_shot(shot);
    ui.app.take_timeline_step(&ui.ctx);
    ui.app.focused_mut().selected_clip = Some(PICTURE);
    assert_eq!(ui.app.focused().open_timeline(), shot);
    let before = Arc::clone(&ui.app.focused().document);
    ui.finish_worker();
    ui.finish_worker();
    render(&mut ui);
    ui.click("Apply take");
    assert_eq!(ui.app.focused().document.tracks, before.tracks);
    assert_eq!(
        ui.app.focused().document.media_pool.len(),
        2,
        "{}",
        ui.app.status
    );
    assert_eq!(ui.doc().clip(AUDIO).unwrap().asset, AssetId(2));
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.app.focused().document, before);
}

#[test]
fn identical_takes_on_two_halves_share_one_asset_and_keep_the_split_fade() {
    let mut ui = saved();
    ui.enter("sample_fade_in", "30000");
    ui.enter("sample_fade_out", "1103");
    ui.click("Set fades");
    let whole = ui.audio(0).project().unwrap();
    let split = whole.start.midpoint(whole.end);
    let half = split - whole.start;
    assert_eq!(half, whole.end - split);
    let envelope = ui.audio(0).envelope().unwrap().clone();
    assert!(envelope.fade_in > half);
    ui.enter("sample_cursor", &split.to_string());
    ui.click("Split");
    ui.click("Next");
    let original = ui.doc().clone();
    let tail = ui.audio(1).envelope().unwrap().clone();
    assert_eq!(tail.offset, half);
    render(&mut ui);
    ui.click("Apply take");
    assert_eq!(ui.audio(1).project().unwrap(), split..whole.end);
    assert_eq!(ui.audio(1).source, 0..half);
    assert_eq!(ui.audio(1).envelope(), Some(&tail));
    assert!(visible(&mut ui, &format!("Envelope +{half} · Locked")));
    ui.click("Set fades");
    let once = ui.doc().clone();
    assert_eq!(ui.audio(1).envelope(), Some(&tail));
    assert_eq!(once.media_pool.len(), 2);
    ui.click("Prev");
    render(&mut ui);
    ui.click("Apply take");
    assert_eq!(ui.audio(0).project().unwrap(), whole.start..split);
    assert_eq!(ui.audio(0).source, 0..half);
    assert_eq!(ui.audio(0).envelope(), Some(&envelope));
    assert!(visible(&mut ui, "Envelope +0 · Locked"));
    assert_eq!(ui.doc().media_pool, once.media_pool);
    for clip in &ui.doc().tracks[1].clips {
        assert_eq!(clip.asset, once.media_pool[1].id);
    }
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc(), &once);
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc(), &original);
}

#[test]
fn cancelled_render_and_wrong_length_can_be_retried_without_a_write() {
    let mut ui = saved();
    ui.app.sample_editor.voice_render = None;
    ui.click("Voice isolation");
    let hold = ui.app.focused().legacy_media().unwrap().hold_work();
    ui.start_click("Render");
    hold.wait(1);
    ui.start_click("Cancel");
    drop(hold);
    ui.finish_worker();
    ui.app.sample_editor.voice_render = Some(|_, _, _, _, _, _| Ok(vec![0.25; 9_600]));
    ui.click("Render");
    ui.finish_worker();
    assert!(visible(&mut ui, "Voice take length changed."));
    ui.app.sample_editor.voice_render = Some(synthetic);
    ui.click("Retry");
    assert!(visible(&mut ui, "Apply take"));
    assert!(!ui.root.path("edit.kinewright-assets/voice").exists());
    assert_eq!(ui.doc().media_pool.len(), 1);
}

#[test]
fn voice_apply_refuses_a_changed_wav_during_the_last_source_check() {
    for missing in [false, true] {
        let mut ui = saved();
        render(&mut ui);
        let before = ui.doc().clone();
        let revision = ui.app.focused().revision;
        ui.app.sample_editor.after_voice_probe = Some(if missing {
            |path| std::fs::remove_file(path).unwrap()
        } else {
            |path| {
                let mut bytes = std::fs::read(path).unwrap();
                *bytes.last_mut().unwrap() ^= 1;
                std::fs::write(path, bytes).unwrap();
            }
        });
        ui.click("Apply take");
        ui.finish_worker();
        assert_eq!(ui.app.focused().revision, revision, "missing {missing}");
        assert_eq!(ui.doc(), &before);
        assert!(visible(&mut ui, "Apply take"));
        if missing {
            ui.app.sample_editor.after_voice_probe = None;
            ui.app.sample_editor.voice_render = None;
            ui.click("Apply take");
            assert_eq!(ui.doc().media_pool.len(), 2);
        }
    }
}

#[test]
fn voice_apply_survives_a_rejected_trim_of_the_same_recording() {
    let mut ui = saved();
    render(&mut ui);
    let before = ui.doc().clone();
    ui.enter("sample_out", "57024");
    ui.click("Trim");
    ui.finish_worker();
    assert_eq!(ui.doc(), &before);
    assert!(visible(&mut ui, "Apply take"));
    ui.app.sample_editor.voice_render = None;
    ui.click("Apply take");
    assert_eq!(ui.doc().media_pool.len(), 2);
    assert_ne!(ui.doc().clip(AUDIO).unwrap().asset, AssetId(1));
}

#[test]
fn failed_storage_retries_the_rendered_samples() {
    let mut ui = saved();
    render(&mut ui);
    let before = ui.doc().clone();
    let directory = ui.root.path("edit.kinewright-assets");
    std::fs::create_dir_all(&directory).unwrap();
    let blocker = directory.join("voice");
    std::fs::write(&blocker, b"keep").unwrap();
    ui.click("Apply take");
    ui.finish_worker();
    assert_eq!(ui.doc(), &before);
    assert_eq!(std::fs::read(&blocker).unwrap(), b"keep");
    std::fs::remove_file(&blocker).unwrap();
    ui.app.sample_editor.voice_render = None;
    ui.click("Apply take");
    assert_eq!(ui.doc().media_pool.len(), 2);
    assert_ne!(ui.doc().clip(AUDIO).unwrap().asset, AssetId(1));
}

#[test]
fn eight_thousand_frame_take_relinks_at_its_probed_duration() {
    use kinewright_core::Analysis as _;
    let mut ui = saved();
    ui.enter("sample_in", "4001");
    ui.enter("sample_out", "12001");
    ui.click("Trim");
    assert_eq!(ui.audio(0).source, 4001..12001);
    render(&mut ui);
    ui.click("Apply take");
    assert_eq!(ui.audio(0).source, 0..8000);
    let mut doc = ui.doc().clone();
    let take = &doc.media_pool[1];
    let moved = ui.root.path("relocated.wav");
    std::fs::rename(&take.path, &moved).unwrap();
    let media = ui.app.focused().media().session.unwrap();
    let probed = media.probe(&moved).unwrap();
    assert_eq!(take.duration, probed.duration);
    assert_eq!(take.fps, probed.fps);
    Operation::RelinkAsset {
        asset: take.id,
        candidate: crate::media_workflow::build_relink_candidate(moved.clone(), &probed),
        allow_unverified_source: false,
    }
    .apply(&mut doc)
    .unwrap();
    assert_eq!(doc.media_pool[1].path, moved);
    assert_eq!(doc.tracks, ui.doc().tracks);
}

fn settle_voice_owner(ui: &mut Inspector) {
    let until = Instant::now() + Duration::from_secs(30);
    loop {
        ui.app.poll_background(&ui.ctx);
        if ui.app.focused().ja1_job.is_none() && ui.app.focused().ja1.is_some() {
            ui.settle();
            if ui.app.focused().ja1_job.is_none() {
                return;
            }
        }
        assert!(Instant::now() < until, "{}", ui.app.status);
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn prepare_studio_cut(ui: &mut Inspector) {
    ui.convert();
    settle_voice_owner(ui);
    ui.app.sample_editor.voice_model = Some(ui.root.path("deep-filter"));
    ui.app.sample_editor.voice_render = Some(synthetic);
    ui.finish_worker();
    ui.finish_worker();
    ui.click("Voice isolation");
    assert!(visible(ui, "Save changes first."));
    assert!(!visible(ui, "Render"));
    ui.click("Voice isolation");
    let converted = ui.doc().clone();
    ui.app.start_ja1(crate::ja1_attachment::Action::Save);
    settle_voice_owner(ui);
    ui.finish_worker();
    ui.finish_worker();
    assert_eq!(ui.doc(), &converted);
}

#[test]
fn studio_storage_refusal_keeps_the_render_for_another_apply() {
    let mut fixtures = crate::studio::tests::fixtures();
    let mut ui = studio_inspector(&mut fixtures);
    prepare_studio_cut(&mut ui);
    let before = ui.doc().clone();
    let revision = ui.app.focused().revision;
    let frames = &ui.audio(0).source;
    let samples = vec![0.25; 2 * usize::try_from(frames.end - frames.start).unwrap()];
    let wav = kinewright_media::voice_take::wav(&samples).unwrap();
    let object = fixtures
        .root
        .path("c2-red.kinewright-assets/studio/objects")
        .join(kinewright_media::sha256_bytes(&wav));
    render(&mut ui);
    // Block only this new WAV, leaving the source and saved project intact.
    std::fs::create_dir(&object).unwrap();
    ui.start_click("Apply take");
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.frame(vec![]);
    assert!(ui.app.focused().ja1_job.is_some(), "{}", ui.app.status);
    // Exercise a paint while the attachment is held by the writer.
    assert!(!visible(&mut ui, "Apply take"));
    settle_voice_owner(&mut ui);
    assert_eq!(ui.doc(), &before);
    assert_eq!(ui.app.focused().revision, revision);
    assert!(object.is_dir());
    std::fs::remove_dir(&object).unwrap();
    assert!(visible(&mut ui, "Apply take"), "{}", ui.app.status);
    ui.click("Apply take");
    settle_voice_owner(&mut ui);
    assert_eq!(
        ui.app.focused().revision.0,
        revision.0 + 1,
        "{}",
        ui.app.status
    );
    assert_eq!(std::fs::read(object).unwrap(), wav);
    assert!(!visible(&mut ui, "Apply take"));
    ui.app.undo();
    settle_voice_owner(&mut ui);
    assert_eq!(ui.doc(), &before);
}

#[test]
fn studio_isolation_applies_one_owned_take_and_restores_the_recording() {
    use kinewright_core::Analysis as _;
    let mut fixtures = crate::studio::tests::fixtures();
    let mut ui = studio_inspector(&mut fixtures);
    let original = ui.doc().clone();
    prepare_studio_cut(&mut ui);
    let before = ui.doc().clone();
    let cut = ui.audio(0).clone();
    let revision = ui.app.focused().revision;
    render(&mut ui);
    assert_eq!(ui.doc(), &before);
    assert_eq!(ui.app.focused().revision, revision);
    ui.click("Apply take");
    settle_voice_owner(&mut ui);
    let after = ui.doc().clone();
    assert_eq!(
        ui.app.focused().revision.0,
        revision.0 + 1,
        "{}",
        ui.app.status
    );
    assert_eq!(after.tracks[0], before.tracks[0]);
    assert_eq!(after.media_pool.len(), before.media_pool.len() + 1);
    let replacement = after.asset(after.clip(AUDIO).unwrap().asset).unwrap();
    assert_ne!(replacement.id, before.clip(AUDIO).unwrap().asset);
    assert_eq!(ui.audio(0).source, 0..cut.source.end - cut.source.start);
    assert_eq!(ui.audio(0).project(), cut.project());
    let media = ui.app.focused().media().session.unwrap();
    media
        .verify_sample_source(replacement, &ExportCancellation::default())
        .unwrap();
    let (_, frames) = media
        .measure_recording(replacement, &ExportCancellation::default())
        .unwrap();
    assert_eq!(frames, cut.source.end - cut.source.start);
    ui.app.undo();
    settle_voice_owner(&mut ui);
    assert_eq!(ui.doc(), &before);
    ui.app.undo();
    settle_voice_owner(&mut ui);
    assert_eq!(ui.doc(), &original);
    ui.app.redo();
    settle_voice_owner(&mut ui);
    assert_eq!(ui.doc(), &before);
    ui.app.redo();
    settle_voice_owner(&mut ui);
    assert_eq!(ui.doc(), &after);
}
