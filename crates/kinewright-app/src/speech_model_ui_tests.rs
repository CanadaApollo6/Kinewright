use super::*;
use crate::{
    app::in1_tests::{in1_harness, in1_shutdown},
    ix1_tests::{click_text, layout_text_position},
    theme::painted_text,
};
use kinewright_core::{Document, MediaAsset};
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{GeneratedMedia, wav_f32},
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while !ready() {
        assert!(Instant::now() < deadline, "{what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// An open project with one sound file, on a private data root that holds no speech model.
fn fresh_computer() -> (KinewrightApp, Arc<FfmpegMediaEngine>, GeneratedMedia) {
    let audio = GeneratedMedia::from_bytes(
        "speech-model-offer",
        "wav",
        &wav_f32(&vec![0.125; 3_200], 16_000, 1),
    );
    let (mut app, engine) = in1_harness(Document::default());
    let asset = app.focused().analysis().probe(audio.path()).unwrap();
    let mut document = Document::default();
    document.media_pool.push(asset);
    app.focused_mut().document = Arc::new(document);
    (app, engine, audio)
}

fn only_asset(app: &KinewrightApp) -> MediaAsset {
    app.focused().document.media_pool[0].clone()
}

fn status(app: &KinewrightApp) -> TranscriptStatus {
    app.focused().analysis().transcript_status(&only_asset(app))
}

fn wait_for_the_offer(app: &KinewrightApp) {
    until("the transcript waits for a model", || {
        matches!(status(app), TranscriptStatus::AwaitingModel { .. })
    });
}

fn press(app: &mut KinewrightApp, ctx: &egui::Context, label: &str) {
    let output = ctx.run_ui(egui::RawInput::default(), |ui| app.transcript_panel(ui));
    let at = layout_text_position(&output, |text| text == label);
    let _ = click_text(ctx, at, egui::PointerButton::Primary, |ui| {
        app.transcript_panel(ui);
    });
}

fn panel_text(app: &mut KinewrightApp, ctx: &egui::Context) -> String {
    painted_text(&ctx.run_ui(egui::RawInput::default(), |ui| app.transcript_panel(ui))).join("\n")
}

#[test]
fn opening_a_project_asks_and_only_the_download_button_downloads() {
    let (mut app, engine, _audio) = fresh_computer();
    let models = engine.speech_models();
    let attempts = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&attempts);
    models.set_test_installer(move |_, _, _, _| {
        counted.fetch_add(1, Ordering::SeqCst);
        Err(recognizer::Error::Model(recognizer::ModelError::Download(
            "no route to host".into(),
        )))
    });
    let downloads = || attempts.load(Ordering::SeqCst);
    let model = recognizer::default_model();
    let size = download_size(model.download_bytes());
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);

    app.focused().request_asset_analysis(only_asset(&app));
    wait_for_the_offer(&app);
    let offer = panel_text(&mut app, &ctx).replace('\n', " ");
    assert!(
        offer.contains(model.name) && offer.contains(&size) && offer.contains("Hugging Face"),
        "{offer}"
    );

    press(&mut app, &ctx, "Not now");
    let declined = panel_text(&mut app, &ctx);
    assert!(declined.contains("Transcripts are off"), "{declined}");
    assert!(!declined.contains("Download ("), "{declined}");
    let settings = painted_text(&ctx.run_ui(egui::RawInput::default(), |ui| {
        app.show_speech_model_settings(ui);
    }))
    .join("\n");
    assert!(
        settings.contains(&format!("Download ({size})")),
        "{settings}"
    );
    app.poll_speech_model(&ctx);
    assert_eq!(downloads(), 0, "asking and declining never downloads");

    press(&mut app, &ctx, "Set up transcripts…");
    press(&mut app, &ctx, &format!("Download ({size})"));
    until("the approved download ends", || models.active().is_none());
    let failed = panel_text(&mut app, &ctx);
    assert!(
        failed.contains("did not download") && failed.contains("no route to host"),
        "{failed}"
    );
    for _ in 0..5 {
        app.poll_speech_model(&ctx);
        let _ = panel_text(&mut app, &ctx);
    }
    assert_eq!(downloads(), 1, "a failed download is not retried by itself");
    press(&mut app, &ctx, &format!("Try again ({size})"));
    until("the second approval runs", || downloads() == 2);
    in1_shutdown(&mut app);
}

#[test]
fn a_running_download_shows_progress_and_can_be_cancelled() {
    let (mut app, engine, _audio) = fresh_computer();
    let models = engine.speech_models();
    models.set_test_installer(|_, _, cancellation, progress| {
        progress(250_000_000, None);
        while !cancellation.is_cancelled() {
            std::thread::sleep(Duration::from_millis(1));
        }
        Err(recognizer::Error::Cancelled)
    });
    let model = recognizer::default_model();
    let size = download_size(model.download_bytes());
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    app.focused().request_asset_analysis(only_asset(&app));
    wait_for_the_offer(&app);
    press(&mut app, &ctx, &format!("Download ({size})"));
    until("progress arrives", || {
        matches!(
            models.state(model),
            SpeechModelState::Downloading {
                downloaded_bytes: 250_000_000,
                ..
            }
        )
    });
    let running = panel_text(&mut app, &ctx);
    assert!(running.contains(&format!("250 MB of {size}")), "{running}");
    press(&mut app, &ctx, "Cancel download");
    assert_eq!(models.state(model), SpeechModelState::Missing);
    let cancelled = panel_text(&mut app, &ctx);
    assert!(
        cancelled.contains(&format!("Download ({size})")) && !cancelled.contains("did not"),
        "{cancelled}"
    );
    in1_shutdown(&mut app);
}

#[test]
fn a_finished_download_transcribes_what_waited_without_another_press() {
    let (mut app, engine, _audio) = fresh_computer();
    let models = engine.speech_models();
    // Stand-in weights: enough to show the request runs again, never to be loaded.
    models.set_test_installer(|model, data, _, _| {
        let root = data.join("models").join(model.id);
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join(model.files[0].name), b"weights")?;
        Ok(root)
    });
    let ctx = egui::Context::default();
    app.focused().request_asset_analysis(only_asset(&app));
    wait_for_the_offer(&app);
    models.download(recognizer::default_model());
    until("the download ends", || models.active().is_none());
    assert_eq!(status(&app), TranscriptStatus::NotRequested);
    app.poll_speech_model(&ctx);
    assert_ne!(status(&app), TranscriptStatus::NotRequested);
    in1_shutdown(&mut app);
}

#[test]
fn download_sizes_read_as_people_see_them() {
    assert_eq!(download_size(2_313_732_064), "2.3 GB");
    assert_eq!(download_size(504_498_240), "504 MB");
    assert_eq!(download_size(999_999_999), "1.0 GB");
    assert_eq!(download_size(0), "0 MB");
}
