use super::*;
use crate::app::in1_tests::{in1_harness_with_engine, in1_shutdown};
use kinewright_core::{Analysis, ColorContext, ColorDescription, DeliveryLane, MediaSourceOrigin};
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{GeneratedMedia, TempDirectory, single_clip_document},
};

fn select_delivery(app: &mut KinewrightApp, ctx: &egui::Context, label: &str) -> ExportSettings {
    let mut draw = |ui: &mut egui::Ui| app.show_export_dialog(ui.ctx());
    let _ = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let painted = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let at = crate::ix1_tests::layout_text_position(&painted, |text| text == label);
    crate::ix1_tests::click_text(ctx, at, egui::PointerButton::Primary, draw);
    let document = &app.focused().document;
    dialog_export_settings(
        document,
        &app.export_dialog,
        document.fps,
        ExportCancellation::default(),
    )
}

fn white_document(
    root: &TempDirectory,
    frames: &str,
) -> (Document, Arc<FfmpegMediaEngine>, GeneratedMedia) {
    let engine = Arc::new(
        FfmpegMediaEngine::new_with_paced_test_audio(
            FfmpegMediaEngine::test_gpu_context().unwrap(),
            root.path("engine"),
        )
        .unwrap(),
    );
    let source = GeneratedMedia::ffmpeg(
        "hdr-dialog",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=white:s=64x64:r=24",
            "-frames:v",
            frames,
            "-c:v",
            "libx264",
            "-x264-params",
            "colorprim=bt709:transfer=bt709:colormatrix=bt709",
            "-pix_fmt",
            "yuv420p",
            "-color_primaries",
            "bt709",
            "-color_trc",
            "bt709",
            "-colorspace",
            "bt709",
            "-color_range",
            "tv",
        ],
        "mp4",
    );
    let media = engine.legacy_media(
        MediaSourceOrigin::new_project().legacy_media().unwrap(),
        Arc::new(Document::default()),
    );
    let mut document = single_clip_document(media.probe(source.path()).unwrap());
    document.color_context = ColorContext::hdr_rec2020();
    (document, engine, source)
}

#[test]
fn export_checks_the_pictures_the_selected_frame_rate_will_deliver() {
    use kinewright_core::{AssetId, ClipId, ColorPrimaries, TrackId};
    let root = TempDirectory::new("hdr-export-grid");
    let (mut document, engine, _source) = white_document(&root, "8");
    let mut insert = document.media_pool[0].clone();
    insert.id = AssetId(2);
    insert.name = "Unsupported insert".into();
    insert.color_description.primaries = ColorPrimaries::DisplayP3;
    let mut upper = document.tracks[0].clone();
    upper.id = TrackId(2);
    upper.clips[0].id = ClipId(2);
    upper.clips[0].asset = insert.id;
    upper.clips[0].timeline_start = TimeCode(1);
    upper.clips[0].source_range = TimeCode(0)..TimeCode(1);
    document.media_pool.push(insert);
    document.tracks.push(upper);
    document.validate().unwrap();
    let (mut app, _engine) = in1_harness_with_engine(document.clone(), engine);
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    app.open_export_dialog();
    select_delivery(&mut app, &ctx, "YouTube HLG · High 10");
    for (rate, blocked) in [(24, true), (12, false), (24, true), (12, false)] {
        app.export_dialog.fps_numerator = rate;
        app.export_dialog.fps_denominator = 1;
        let check = app.cached_export_conformance().unwrap();
        assert_eq!(
            check
                .blocking
                .iter()
                .any(|issue| issue.code == "unsupported_source_color"
                    && issue.asset == Some(AssetId(2))),
            blocked,
            "{rate} fps {check:?}"
        );
        assert_eq!(check.export_ready(), !blocked, "{rate} fps {check:?}");
    }
    let settings = dialog_export_settings(
        &document,
        &app.export_dialog,
        Rational::new(12, 1).unwrap(),
        ExportCancellation::default(),
    );
    deliver(&mut app, &ctx, &root.path("half-rate.mp4"), &settings);
    let light = app
        .export_dialog
        .verification
        .as_ref()
        .unwrap()
        .light
        .as_ref()
        .unwrap();
    assert_eq!(light.binding.fps, settings.fps);
    app.export_dialog.fps_numerator = 24;
    assert!(
        app.export_dialog
            .current_review(app.focused().id, app.focused().revision.0)
            .is_none()
    );
    app.start_export();
    assert!(app.export_job.is_none());
    assert!(app.export_dialog.verification.is_none());
    in1_shutdown(&mut app);
}

#[test]
fn hdr_project_can_select_high10_hlg_and_switch_back_to_sdr() {
    let root = TempDirectory::new("hdr-export-dialog");
    let (document, engine, source) = white_document(&root, "4");
    let before = serde_json::to_vec(&document).unwrap();
    let (mut app, _engine) = in1_harness_with_engine(document.clone(), engine);
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    app.open_export_dialog();
    let hlg = select_delivery(&mut app, &ctx, "YouTube HLG · High 10");
    assert_eq!(
        hlg.managed_lane(&document).unwrap(),
        Some(DeliveryLane::YoutubeHlg)
    );
    assert_eq!(hlg.delivery_color, ColorDescription::youtube_hlg());
    app.export_dialog.output = String::new();
    app.start_export();
    assert!(app.export_job.is_none());
    assert_eq!(app.export_dialog.delivery(), MovieDelivery::YoutubeHlg);
    deliver(&mut app, &ctx, &root.path("hlg.mp4"), &hlg);
    refused_retry(&mut app, source.path());
    deliver(&mut app, &ctx, &root.path("hlg.mp4"), &hlg);
    for (label, depth) in [
        ("SDR · 10-bit", DeliveryEncodeDepth::Ten),
        ("SDR · 8-bit", DeliveryEncodeDepth::Eight),
    ] {
        let settings = select_delivery(&mut app, &ctx, label);
        assert_eq!(
            settings.managed_lane(&document).unwrap(),
            Some(DeliveryLane::SdrFromHdr)
        );
        assert!(
            app.export_dialog
                .current_review(app.focused().id, app.focused().revision.0)
                .is_none()
        );
        deliver(&mut app, &ctx, &root.path("sdr.mp4"), &settings);
        let expected = DeliveryProfile::SourceMaster.export_settings(
            &document,
            depth,
            ExportCancellation::default(),
        );
        assert_eq!(
            serde_json::to_vec(&settings).unwrap(),
            serde_json::to_vec(&expected).unwrap()
        );
    }
    assert_eq!(
        serde_json::to_vec(&*app.focused().document).unwrap(),
        before
    );
    app.focused_mut()
        .send_manual_command(kinewright_core::Command::Undo)
        .unwrap();
    assert!(app.focused().history_pending());
    app.start_export();
    assert!(app.export_job.is_none());
    in1_shutdown(&mut app);
}

fn review_text(dialog: &mut ExportDialog, project: u64, revision: u64) -> Vec<String> {
    let ctx = egui::Context::default();
    crate::theme::install(&ctx);
    let mut text = Vec::new();
    let mut offset = 0.0;
    let body = ExportDialogBodyContext {
        project_color_pipeline: &[],
        color_pipeline_reset_needed: false,
        conformance: &Ok(ExportConformance::default()),
        export_blocked: false,
        caption_cues: &Ok(Vec::new()),
        job_progress: None,
        other_export: false,
        project,
        revision,
    };
    for _ in 0..6 {
        let mut height = 0.0;
        let painted = ctx.run_ui(egui::RawInput::default(), |ui| {
            ui.set_max_width(700.0);
            height = egui::ScrollArea::vertical()
                .max_height(EXPORT_DIALOG_MAX_BODY_HEIGHT)
                .vertical_scroll_offset(offset)
                .show(ui, |ui| export_dialog_body(ui, dialog, &body))
                .content_size
                .y;
        });
        text.extend(crate::theme::painted_text(&painted));
        offset += EXPORT_DIALOG_MAX_BODY_HEIGHT;
        if offset >= height {
            break;
        }
    }
    text
}

fn refused_retry(app: &mut KinewrightApp, path: &std::path::Path) {
    let bytes = std::fs::read(path).unwrap();
    let mut replacement = bytes.clone();
    replacement[0] ^= 1;
    std::fs::write(path, replacement).unwrap();
    app.start_export();
    assert!(app.export_job.is_none(), "{}", app.status);
    assert_eq!(app.export_dialog.delivery(), MovieDelivery::YoutubeHlg);
    assert!(
        app.export_dialog
            .current_review(app.focused().id, app.focused().revision.0)
            .is_none(),
        "a refused retry must retire the previous movie review"
    );
    assert!(app.export_dialog.audio_verification.is_none());
    assert!(app.export_dialog.audio_report.is_none());
    std::fs::write(path, bytes).unwrap();
}

fn deliver(
    app: &mut KinewrightApp,
    ctx: &egui::Context,
    output: &std::path::Path,
    settings: &ExportSettings,
) {
    app.export_dialog.output = output.display().to_string();
    app.start_export();
    assert!(app.export_job.is_some(), "{}", app.status);
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    while app.export_job.is_some() {
        app.poll_export(ctx);
        assert!(std::time::Instant::now() < deadline, "{}", app.status);
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(output.is_file(), "{}", app.status);
    let project = app.focused();
    let (id, revision) = (project.id, project.revision.0);
    let review = app.export_dialog.current_review(id, revision).unwrap();
    let Some(ExportVerification::Measured(verified)) = &review.picture else {
        panic!("no decoded verification: {:?}", review.picture);
    };
    assert_eq!(verified.output_path, output);
    assert_eq!(verified.tags.expected, settings.delivery_color);
    assert!(verified.tags.conforming, "{:?}", verified.tags);
    assert!(verified.technical_pass, "{:?}", verified.exceptions);
    assert_eq!(
        verified.decoded_pixel_format,
        app.export_dialog.delivery().depth().pixel_format()
    );
    let light = review.light.as_ref().unwrap();
    assert_eq!(
        Some(light.binding.lane),
        settings.managed_lane(&project.document).unwrap()
    );
    assert!(light.complete);
    assert_eq!(light.frames_measured, 4);
    let expected = if light.binding.lane == DeliveryLane::YoutubeHlg {
        203.0
    } else {
        88.24
    };
    assert!((light.max_cll_nits - expected).abs() < 1.0, "{light:?}");
    assert!((light.max_fall_nits - expected).abs() < 1.0, "{light:?}");
    let label = review.light_label().unwrap();
    assert!(label.contains("MaxCLL") && label.contains("MaxFALL"));
    eprintln!(
        "{} {:?} {label}",
        verified.decoded_pixel_format, verified.probed
    );
    let transfer = format!("probed {:?}", settings.delivery_color.transfer);
    let text = review_text(&mut app.export_dialog, id, revision);
    assert!(app.export_dialog.current_review(id, revision).is_some());
    assert!(text.contains(&label), "{text:?}");
    assert!(
        text.iter().any(|line| line.ends_with(&transfer)),
        "{text:?}"
    );
    app.export_dialog.output.push('x');
    assert!(app.export_dialog.current_review(id, revision).is_none());
    app.export_dialog.output.pop();
    assert!(app.export_dialog.current_review(id + 1, revision).is_none());
    assert!(app.export_dialog.current_review(id, revision + 1).is_none());
}

#[test]
fn hlg_requires_an_hdr_working_space_and_ignores_monitor_settings() {
    let mut document = Document::default();
    let rejected = export_conformance(
        &document,
        tests::master_key(&document, MovieDelivery::YoutubeHlg),
    )
    .unwrap();
    assert!(!rejected.export_ready());
    let mut dialog = tests::fresh_export_dialog();
    dialog.follow_delivery(1, &document);
    assert!(dialog.hdr_delivery().is_none());
    let mut settings = MovieDelivery::YoutubeHlg.settings(
        DeliveryProfile::SourceMaster,
        &document,
        ExportCancellation::default(),
    );
    assert!(matches!(
        settings.managed_lane(&document),
        Err(MediaError::DeliveryColor(_))
    ));
    document.color_context = ColorContext::hdr_rec2020();
    document.color_context.management.preview.target_peak_nits = Some(150);
    assert_eq!(
        settings.managed_lane(&document).unwrap(),
        Some(DeliveryLane::YoutubeHlg)
    );
    dialog.follow_delivery(1, &document);
    *dialog.hdr_delivery().unwrap() = MovieDelivery::YoutubeHlg;
    dialog.follow_delivery(2, &document);
    assert_eq!(
        dialog.delivery(),
        MovieDelivery::Sdr(DeliveryEncodeDepth::Eight)
    );
    *dialog.hdr_delivery().unwrap() = MovieDelivery::YoutubeHlg;
    dialog.follow_delivery(2, &Document::default());
    assert!(dialog.hdr_delivery().is_none());
    assert_eq!(
        dialog.delivery(),
        MovieDelivery::Sdr(DeliveryEncodeDepth::Eight)
    );
    settings.delivery_color.bit_depth = kinewright_core::ColorBitDepth::Eight;
    assert!(matches!(
        settings.managed_lane(&document),
        Err(MediaError::DeliveryColor(_))
    ));
}

#[test]
fn plain_sdr_and_hdr_job_bytes_follow_each_profile_independently_of_preview() {
    for aspect in std::iter::once(None).chain(DeliveryAspect::ALL.map(Some)) {
        let profile = export_delivery_profile(aspect);
        for depth in DeliveryEncodeDepth::ALL {
            let mut document = Document::default();
            let mut dialog = tests::fresh_export_dialog();
            dialog.delivery_aspect = aspect;
            dialog.delivery_bit_depth = depth;
            let job = |dialog: &ExportDialog, document: &Document| {
                dialog_export_settings(
                    document,
                    dialog,
                    document.fps,
                    ExportCancellation::default(),
                )
            };
            let expected = profile.export_settings(&document, depth, ExportCancellation::default());
            dialog.follow_delivery(1, &document);
            assert_eq!(
                serde_json::to_vec(&job(&dialog, &document)).unwrap(),
                serde_json::to_vec(&expected).unwrap()
            );
            document.color_context = ColorContext::hdr_rec2020();
            dialog.follow_delivery(1, &document);
            let before = job(&dialog, &document);
            document.color_context.management.preview.target_peak_nits = Some(150);
            let bytes = serde_json::to_vec(&before).unwrap();
            assert_eq!(serde_json::to_vec(&job(&dialog, &document)).unwrap(), bytes);
            assert_eq!(
                before.managed_lane(&document).unwrap(),
                Some(DeliveryLane::SdrFromHdr)
            );
            assert_eq!(bytes, serde_json::to_vec(&expected).unwrap());
            let mut hlg = expected;
            hlg.delivery_color = ColorDescription::youtube_hlg();
            *dialog.hdr_delivery().unwrap() = MovieDelivery::YoutubeHlg;
            let selected = job(&dialog, &document);
            let bytes = serde_json::to_vec(&selected).unwrap();
            assert_eq!(bytes, serde_json::to_vec(&hlg).unwrap());
            let restored: ExportSettings = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(
                restored.managed_lane(&document).unwrap(),
                Some(DeliveryLane::YoutubeHlg)
            );
        }
    }
}

#[test]
fn cancelled_export_preflight_never_reports_a_colour_error() {
    let profile = DeliveryProfile::SourceMaster;
    let document = Document {
        color_context: ColorContext::hdr_rec2020(),
        duration: TimeCode(4),
        ..Document::default()
    };
    let settings =
        MovieDelivery::YoutubeHlg.settings(profile, &document, ExportCancellation::default());
    assert!(worker_conformance(&document, profile, &settings).is_ok());
    settings.cancellation.cancel();
    let stopped = worker_conformance(&document, profile, &settings);
    assert!(matches!(stopped, Err(MediaError::Cancelled)), "{stopped:?}");
}
