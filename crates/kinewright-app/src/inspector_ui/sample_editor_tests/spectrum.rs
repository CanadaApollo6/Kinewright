use super::*;
use egui::emath::Numeric;

fn whistle(doc: &mut Document) {
    paged_recording(doc);
    let asset = &mut doc.media_pool[0];
    let samples = (0..57_023)
        .flat_map(|n| {
            let phase = f64::from(n) * std::f64::consts::TAU / 48_000.;
            let tone = if (16_000..40_000).contains(&n) {
                (phase * 3004.).sin() * 0.4
            } else {
                0.
            };
            [f32::from_f64((phase * 440.).sin() * 0.2 + tone); 2]
        })
        .collect::<Vec<_>>();
    std::fs::write(&asset.path, wav_f32(&samples, 48_000, 2)).unwrap();
    asset.source_fingerprint = kinewright_media::source_fingerprint(&asset.path).unwrap();
}

fn draw(ui: &mut Inspector) {
    draw_box(ui, (0.25, 2930.), (0.75, 3070.));
}

fn draw_box(ui: &mut Inspector, start: (f32, f64), end: (f32, f64)) {
    let rect = ui.rect("spectral_plot");
    let at = |time: f32, hz: f64| {
        egui::pos2(
            rect.left() + time * rect.width(),
            rect.bottom() - f32::from_f64((1. + hz / 500.).ln() / 49_f64.ln()) * rect.height(),
        )
    };
    drag(ui, at(start.0, start.1), at(end.0, end.1));
}

fn drag(ui: &mut Inspector, start: egui::Pos2, end: egui::Pos2) {
    let button = |pos, pressed| Event::PointerButton {
        pos,
        button: PointerButton::Primary,
        pressed,
        modifiers: Modifiers::NONE,
    };
    ui.frame(vec![Event::PointerMoved(start), button(start, true)]);
    ui.frame(vec![Event::PointerMoved(end)]);
    ui.frame(vec![button(end, false)]);
}

#[test]
fn spectral_repair_uses_trimmed_source_samples_and_one_undo_per_action() {
    let mut ui = Inspector::new(whistle);
    let picture = ui.doc().tracks[0].clone();
    ui.enter("sample_in", "4000");
    ui.enter("sample_out", "52000");
    ui.click("Trim");
    ui.click("1 →");
    assert_eq!(ui.audio(0).source, 4000..52_000);
    assert_eq!(ui.audio(0).at, 4001);
    let original = ui.doc().tracks.clone();
    ui.click("Spectral repair");
    draw(&mut ui);
    ui.enter("spectral_db", "30.5");
    assert_eq!(ui.doc().tracks, original);
    ui.click("Apply");
    let applied = ui.doc().tracks.clone();
    let repair =
        |ui: &Inspector| serde_json::to_value(ui.audio(0)).unwrap()["settings"]["repair"].clone();
    assert_eq!(
        repair(&ui),
        serde_json::json!({
            "frames": {"start": 16000, "end": 40000},
            "band_hz": {"start": 2930, "end": 3070},
            "attenuation_tenth_db": 305,
            "enabled": true
        })
    );
    ui.click("Go to selection");
    ui.assert_cursor("28001");
    ui.click("Loop");
    assert!(ui.app.edit_loop.is_some(), "{}", ui.app.status);
    ui.click("Bypass");
    assert_eq!(ui.doc().tracks, applied);
    ui.click("Stop loop");
    ui.click("Bypass");
    assert_eq!(repair(&ui)["enabled"], false);
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc().tracks, applied);
    ui.app.redo();
    ui.settle();
    assert_eq!(repair(&ui)["enabled"], false);
    ui.click("Enable");
    assert_eq!(ui.doc().tracks, applied);
    ui.click("Remove");
    assert_eq!(ui.doc().tracks, original);
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.doc().tracks, applied);
    assert_eq!(ui.doc().tracks[0], picture);
}

fn saved(doc: &mut Document) {
    whistle(doc);
    kinewright_core::Operation::EditSampleAudio {
        clip: AUDIO,
        edit: kinewright_core::AudioEdit::SpectralRepair {
            repair: Some(kinewright_core::SpectralCorrection {
                frames: 16_000..40_000,
                band_hz: 2930..3070,
                attenuation_tenth_db: 300,
                enabled: true,
            }),
        },
    }
    .apply(doc)
    .unwrap();
}

fn assert_field(ui: &mut Inspector, name: &str, expected: &str) {
    let field = ui.rect(name);
    let rows = texts(&ui.frame(vec![]));
    assert!(
        rows.iter()
            .any(|(value, rect)| value == expected && field.contains(rect.center())),
        "expected {expected} in {field:?}, got {rows:?}"
    );
}

fn plot_visible(ui: &mut Inspector) -> bool {
    ui.frame(vec![]);
    crate::mixer_ui::take_strip_rects()
        .iter()
        .any(|(name, _)| name == "spectral_plot")
}

#[test]
fn reopened_repair_keeps_both_edges_after_split_zoom_and_page() {
    let mut ui = Inspector::new(saved);
    assert!(!plot_visible(&mut ui));
    ui.enter("sample_cursor", "28000");
    ui.click("Split");
    ui.click("Next");
    assert_eq!(ui.audio(1).source, 28_000..57_023);
    let original = ui.doc().tracks.clone();
    ui.click("Spectral repair");
    for id in ["spectral_in", "spectral_next"] {
        let pos = ui.rect(id).center();
        ui.click_at(pos);
        ui.finish_worker();
        assert_field(&mut ui, "spectral_start", "16000");
        assert_field(&mut ui, "spectral_end", "40000");
    }
    ui.click("Go to selection");
    ui.assert_cursor("34000");
    ui.finish_worker();
    assert!(plot_visible(&mut ui));
    assert_eq!(ui.doc().tracks, original);
    ui.enter("spectral_low", "2925");
    ui.click("Apply");
    let saved = ui.audio(1).spectral_repair().unwrap();
    assert_eq!(saved.frames, 16_000..40_000);
    assert_eq!(saved.band_hz, 2925..3070);
    assert_eq!(ui.audio(0).spectral_repair().unwrap().band_hz, 2930..3070);
}

#[test]
fn hidden_repair_can_be_bypassed_and_removed_without_enabling_it() {
    let mut ui = Inspector::new(saved);
    ui.enter("sample_cursor", "9000");
    ui.click("Split");
    ui.click("Spectral repair");
    ui.click("Bypass");
    ui.click("Enable");
    assert!(!ui.audio(0).spectral_repair().unwrap().enabled);
    ui.click("Remove");
    assert!(ui.audio(0).spectral_repair().is_none());
    assert!(ui.audio(1).spectral_repair().unwrap().enabled);
}

#[test]
fn narrow_panel_rejects_empty_ranges_overruns_and_invalid_attenuation() {
    let mut ui = Inspector::new(whistle);
    let original = ui.doc().tracks.clone();
    ui.click("Spectral repair");
    ui.click("Apply");
    assert_eq!(ui.doc().tracks, original);
    draw(&mut ui);
    let rows = texts(&ui.frame(vec![]));
    for (label, rect) in rows.iter().take_while(|(label, _)| label != "Take") {
        assert!(
            rect.left() >= -1. && rect.right() <= 277.,
            "{label} at {rect:?}"
        );
    }
    for (id, invalid, valid) in [
        ("spectral_start", "57023", "16000"),
        ("spectral_end", "57024", "40000"),
        ("spectral_high", "2930", "3070"),
        ("spectral_high", "24001", "3070"),
        ("spectral_db", "120.1", "30"),
        ("spectral_db", "NaN", "30"),
    ] {
        ui.enter(id, invalid);
        ui.click("Apply");
        assert_eq!(ui.doc().tracks, original, "{id} = {invalid}");
        ui.enter(id, valid);
    }
    ui.click("Apply");
    assert_eq!(
        ui.audio(0).spectral_repair().unwrap().frames,
        16_000..40_000
    );
}

#[test]
fn stale_spectral_reads_and_checked_edits_do_not_follow_a_new_target() {
    let mut ui = Inspector::new(whistle);
    ui.start_click("Spectral repair");
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.app.focused_mut().selected_clip = Some(AUDIO);
    assert!(!plot_visible(&mut ui));
    ui.click("Spectral repair");
    draw(&mut ui);
    ui.start_click("Apply");
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.app
        .send_operations(vec![super::super::clip_audio_operation(AUDIO, -40, 0, 0)]);
    ui.settle();
    assert_eq!(ui.doc().clip(AUDIO).unwrap().audio_gain_tenth_db, -40);
    assert!(!plot_visible(&mut ui));
    ui.finish_worker();
    assert!(ui.audio(0).spectral_repair().is_none());
    assert!(plot_visible(&mut ui));
    ui.click("Apply");
    assert!(ui.audio(0).spectral_repair().is_none());
}

#[test]
fn replacement_cannot_supply_the_next_plot_or_accept_a_cached_selection() {
    for replot in [true, false] {
        let mut ui = Inspector::new(whistle);
        ui.click("Spectral repair");
        draw(&mut ui);
        ui.replace_wav(57_023);
        if replot {
            let pos = ui.rect("spectral_in").center();
            ui.click_at(pos);
            ui.finish_worker();
        } else {
            ui.click("Apply");
        }
        ui.assert_changed();
        assert!(ui.audio(0).spectral_repair().is_none());
        assert!(!plot_visible(&mut ui));
    }
}

#[test]
fn studio_repairs_the_admitted_recording_even_after_its_locator_changes() {
    let mut fixtures = crate::studio::tests::fixtures();
    let mut ui = Inspector::new(|_| {});
    crate::studio::tests::attach(&mut ui.app, fixtures.owners.remove(0));
    ui.app.sync_studio_selection();
    let deadline = Instant::now() + Duration::from_secs(30);
    while ui.app.focused().ja1.is_none() || ui.app.focused().studio.manual_inputs.is_none() {
        ui.app.poll_background(&ui.ctx);
        assert!(Instant::now() < deadline, "{}", ui.app.status);
        std::thread::sleep(Duration::from_millis(5));
    }
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.settle();
    ui.app.focused_mut().selected_clip = Some(AUDIO);
    ui.convert();
    assert_eq!(ui.audio(0).decoded_frames, 24_000);
    ui.click("Spectral repair");
    draw(&mut ui);
    ui.click("Apply");
    assert_eq!(ui.audio(0).spectral_repair().unwrap().band_hz, 2930..3070);
    ui.enter("spectral_db", "9.");
    ui.click("Bypass");
    assert!(!ui.audio(0).spectral_repair().unwrap().enabled);
    assert_field(&mut ui, "spectral_db", "9.");
}

fn press_space(ui: &mut Inspector, playing: bool) {
    ui.frame(
        [true, false]
            .map(|pressed| Event::Key {
                key: egui::Key::Space,
                physical_key: None,
                pressed,
                repeat: false,
                modifiers: Modifiers::NONE,
            })
            .into(),
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    while ui.app.playing != playing {
        ui.settle();
        assert!(Instant::now() < deadline, "{}", ui.app.status);
        std::thread::yield_now();
    }
}

fn draft() -> Inspector {
    let mut ui = Inspector::new(|doc| {
        whistle(doc);
        doc.tracks[0].clips.clear();
        doc.tracks[1].clips[0].link = None;
        doc.media_pool[0].kind = MediaKind::Audio;
        doc.media_pool[0].resolution = None;
    });
    ui.click("Spectral repair");
    draw(&mut ui);
    ui.enter("spectral_db", "21.5");
    let pos = ui.rect("spectral_in").center();
    ui.click_at(pos);
    ui.finish_worker();
    assert!(plot_visible(&mut ui));
    ui
}

fn resume_draft(ui: &mut Inspector) {
    assert!(!plot_visible(ui));
    ui.finish_worker();
    assert!(plot_visible(ui));
    assert!(texts(&ui.frame(vec![])).iter().any(|(s, _)| s == "561 ms"));
    ui.click("Apply");
    let repair = ui.audio(0).spectral_repair().unwrap();
    assert_eq!(repair.frames, 16_658..43_568);
    assert_eq!(repair.band_hz, 2930..3070);
    assert_eq!(repair.attenuation_tenth_db, 215);
}

#[test]
fn spectral_draft_survives_space_play_pause() {
    let mut ui = draft();
    ui.app.media_events = ui.app.playback.events();
    ui.app
        .focused()
        .media()
        .playback
        .set_document(Arc::clone(ui.app.focused().view()));
    press_space(&mut ui, true);
    assert!(!plot_visible(&mut ui));
    assert!(!texts(&ui.frame(vec![])).iter().any(|(s, _)| s == "Apply"));
    press_space(&mut ui, false);
    resume_draft(&mut ui);
}

#[test]
fn spectral_draft_survives_forced_source_check() {
    let mut ui = draft();
    let asset = ui.doc().media_pool[0].clone();
    ui.app.force_source_edit_media_revalidation(&asset).unwrap();
    assert!(!texts(&ui.frame(vec![])).iter().any(|(s, _)| s == "Apply"));
    assert!(!plot_visible(&mut ui));
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.settle();
    resume_draft(&mut ui);
}

#[test]
fn blocked_spectral_read_retires_before_the_next_plot() {
    let mut ui = draft();
    let grant = ui.app.focused().legacy_media().unwrap();
    let hold = grant.hold_work();
    let pos = ui.rect("spectral_next").center();
    ui.click_at(pos);
    hold.wait(1);
    ui.app.playing = true;
    assert!(!plot_visible(&mut ui));
    drop(hold);
    ui.finish_worker();
    assert!(grant.is_quiescent());
    ui.app.playing = false;
    resume_draft(&mut ui);
}

#[test]
fn failed_spectrum_waits_for_retry_after_source_check() {
    let mut ui = Inspector::new(|doc| {
        paged_recording(doc);
        let asset = &mut doc.media_pool[0];
        std::fs::write(&asset.path, wav_f32(&vec![0.; 57_022 * 2], 48_000, 2)).unwrap();
        asset.source_fingerprint = kinewright_media::source_fingerprint(&asset.path).unwrap();
    });
    ui.start_click("Spectral repair");
    drop(std::mem::take(&mut ui.app.media_workers));
    let rows = texts(&ui.frame(vec![]));
    assert!(
        rows.iter().any(|(s, _)| s == "Recording length changed."),
        "{rows:?}"
    );
    assert!(!plot_visible(&mut ui));
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.settle();
    for _ in 0..4 {
        let rows = texts(&ui.finish_worker());
        assert!(rows.iter().any(|(s, _)| s == "Retry spectrum"), "{rows:?}");
    }
    assert!(ui.app.media_workers.is_empty());
    let hold = ui.app.focused().legacy_media().unwrap().hold_work();
    ui.start_click("Retry spectrum");
    let rows = texts(&ui.frame(vec![]));
    hold.wait(1);
    assert!(!rows.iter().any(|(s, _)| s == "Retry spectrum"));
    drop(hold);
    let rows = texts(&ui.finish_worker());
    assert!(
        rows.iter().any(|(s, _)| s == "Recording length changed."),
        "{rows:?}"
    );
}

#[test]
fn resizing_a_partly_visible_repair_respects_both_time_limits() {
    let mut ui = Inspector::new(|doc| {
        let asset = &mut doc.media_pool[0];
        std::fs::write(&asset.path, wav_f32(&vec![0.; 2_880_000 * 2], 48_000, 2)).unwrap();
        asset.source_fingerprint = kinewright_media::source_fingerprint(&asset.path).unwrap();
        asset.duration = TimeCode(1799);
        for track in &mut doc.tracks {
            track.clips[0].source_range = TimeCode(0)..TimeCode(1799);
            track.clips[0].timeline_start = TimeCode::ZERO;
        }
        doc.duration = TimeCode(1799);
        kinewright_core::Operation::EditSampleAudio {
            clip: AUDIO,
            edit: kinewright_core::AudioEdit::Convert {
                decoded_frames: 2_880_000,
            },
        }
        .apply(doc)
        .unwrap();
    });
    assert_eq!(ui.audio(0).source, 0..2_880_000);
    ui.enter("sample_cursor", "1440000");
    ui.click("Spectral repair");
    ui.enter("spectral_low", "500");
    ui.enter("spectral_high", "10000");
    for (start, end, direction) in [("0", "1440000", 1.), ("1440000", "2880000", -1.)] {
        ui.enter("spectral_start", start);
        ui.enter("spectral_end", end);
        let rect = ui.rect("spectral_plot");
        let edge = rect.center();
        let offset = egui::vec2(rect.width() * 0.25 * direction, 0.);
        drag(&mut ui, edge, edge - offset);
        if direction > 0. {
            assert_field(&mut ui, "spectral_end", "1392000");
        } else {
            assert_field(&mut ui, "spectral_start", "1488000");
        }
        drag(&mut ui, edge - offset, edge + offset);
        assert_field(&mut ui, "spectral_start", start);
        assert_field(&mut ui, "spectral_end", end);
    }
    ui.enter("spectral_start", "1439999");
    ui.click("Apply");
    assert!(ui.audio(0).spectral_repair().is_none());
}

#[test]
fn spectral_draft_survives_a_loop_without_reusing_its_old_plot() {
    let mut ui = draft();
    ui.click("Go to selection");
    let at = (ui.audio(0).at + 30113 - ui.audio(0).source.start).to_string();
    ui.assert_cursor(&at);
    ui.click("Loop");
    assert!(ui.app.edit_loop.is_some(), "{}", ui.app.status);
    assert!(!plot_visible(&mut ui));
    assert!(ui.audio(0).spectral_repair().is_none());
    ui.start_click("Stop loop");
    assert!(ui.app.edit_loop.is_none());
    resume_draft(&mut ui);
    ui.assert_cursor(&at);
}

#[test]
fn spectral_draft_drops_a_queued_plot_when_comparison_ends() {
    let mut ui = draft();
    let next = ui.rect("spectral_next").center();
    ui.click_at(next);
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.app.branch_review_generation += 1;
    // No Inspector repaint happened during the comparison. The old reader
    // already queued success, which must not publish in this generation.
    resume_draft(&mut ui);
}

#[test]
fn saved_toggles_keep_the_replacement_box_cut_and_zoom_until_apply() {
    let mut ui = Inspector::new(whistle);
    ui.click("Spectral repair");
    draw(&mut ui);
    ui.click("Apply");
    let mut saved = ui.audio(0).spectral_repair().unwrap().clone();
    assert!(!plot_visible(&mut ui));
    ui.finish_worker();
    draw_box(&mut ui, (0.1, 5000.), (0.6, 6000.));
    ui.enter("spectral_db", "21.5");
    let zoom = ui.rect("spectral_in").center();
    ui.click_at(zoom);
    ui.finish_worker();
    for (button, enabled) in [("Bypass", false), ("Enable", true)] {
        assert_field(&mut ui, "spectral_start", "8585");
        ui.click(button);
        saved.enabled = enabled;
        assert_eq!(ui.audio(0).spectral_repair(), Some(&saved));
        let hold = ui.app.focused().legacy_media().unwrap().hold_work();
        assert!(!plot_visible(&mut ui));
        ui.start_click("Apply");
        drop(hold);
        ui.finish_worker();
        assert_eq!(ui.audio(0).spectral_repair(), Some(&saved));
        assert!(plot_visible(&mut ui));
        assert_field(&mut ui, "spectral_start", "8585");
        assert_field(&mut ui, "spectral_end", "35495");
        assert_field(&mut ui, "spectral_low", "5000");
        assert_field(&mut ui, "spectral_high", "6000");
        assert_field(&mut ui, "spectral_db", "21.5");
        assert!(texts(&ui.frame(vec![])).iter().any(|(s, _)| s == "561 ms"));
    }
    ui.click("Apply");
    let replacement = ui.audio(0).spectral_repair().unwrap();
    assert_eq!(replacement.frames, 8585..35_495);
    assert_eq!(replacement.band_hz, 5000..6000);
    assert_eq!(replacement.attenuation_tenth_db, 215);
    ui.app.undo();
    ui.settle();
    assert_eq!(ui.audio(0).spectral_repair(), Some(&saved));
    assert_field(&mut ui, "spectral_low", "2930");
    ui.click("Remove");
    ui.click("Apply");
    assert!(ui.audio(0).spectral_repair().is_none());
}

#[test]
fn outstanding_spectrum_finishes_across_source_revalidation() {
    let mut ui = draft();
    let asset = ui.doc().media_pool[0].clone();
    let next = ui.rect("spectral_next").center();
    let hold = ui.app.focused().legacy_media().unwrap().hold_work();
    ui.click_at(next);
    hold.wait(1);
    ui.app.force_source_edit_media_revalidation(&asset).unwrap();
    hold.wait(2);
    assert!(!plot_visible(&mut ui));
    assert!(!texts(&ui.frame(vec![])).iter().any(|(s, _)| s == "Apply"));
    drop(hold);
    drop(std::mem::take(&mut ui.app.media_workers));
    assert!(!plot_visible(&mut ui));
    ui.settle();
    assert!(
        plot_visible(&mut ui),
        "the original read must finish without restarting"
    );
    assert_field(&mut ui, "spectral_db", "21.5");
}

#[test]
fn replacement_does_not_follow_a_toggle_into_undo_redo_or_another_selection() {
    let mut ui = Inspector::new(saved);
    ui.click("Spectral repair");
    ui.enter("spectral_db", "12.");
    ui.click("Bypass");
    ui.app.undo();
    ui.settle();
    ui.app.redo();
    ui.settle();
    assert!(!ui.audio(0).spectral_repair().unwrap().enabled);
    assert_field(&mut ui, "spectral_db", "30.0");
    ui.enter("spectral_db", "12.");
    ui.click("Enable");
    ui.app.focused_mut().selected_clip = Some(AUDIO);
    assert!(!plot_visible(&mut ui));
    ui.click("Spectral repair");
    assert_field(&mut ui, "spectral_db", "30.0");
}

#[test]
fn queued_spectrum_waits_for_local_revalidation_and_still_needs_authority() {
    for replace in [true, false] {
        let mut ui = Inspector::new(whistle);
        let asset = ui.doc().media_pool[0].clone();
        ui.start_click("Spectral repair");
        drop(std::mem::take(&mut ui.app.media_workers));
        if replace {
            ui.replace_wav(57_023);
        }
        ui.app.force_source_edit_media_revalidation(&asset).unwrap();
        assert!(!plot_visible(&mut ui));
        drop(std::mem::take(&mut ui.app.media_workers));
        ui.settle();
        if replace {
            ui.assert_changed();
        } else {
            ui.app.focused().source_admission.revoke_legacy_media();
        }
        assert!(!plot_visible(&mut ui));
        assert!(!texts(&ui.frame(vec![])).iter().any(|(s, _)| s == "Apply"));
    }
}

#[test]
fn queued_studio_spectrum_rechecks_the_admitted_object_after_refresh() {
    use std::io::Write as _;

    let mut fixtures = crate::studio::tests::fixtures();
    let mut ui = studio_inspector(&mut fixtures);
    ui.convert();
    let asset = ui.doc().media_pool[0].clone();
    ui.start_click("Spectral repair");
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.app.force_source_edit_media_revalidation(&asset).unwrap();
    assert!(!plot_visible(&mut ui));
    let object = fixtures
        .root
        .path("c2-red.kinewright-assets/studio/objects")
        .join(asset.source_fingerprint.content_sha256.as_deref().unwrap());
    std::fs::OpenOptions::new()
        .append(true)
        .open(object)
        .unwrap()
        .write_all(&[0])
        .unwrap();
    drop(std::mem::take(&mut ui.app.media_workers));
    ui.settle();
    assert!(!plot_visible(&mut ui));
    let rows = texts(&ui.finish_worker());
    assert!(rows.iter().any(|(s, _)| s == "Retry spectrum"), "{rows:?}");
    assert!(!plot_visible(&mut ui));
}
