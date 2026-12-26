use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use super::*;
use crate::{
    app::in1_tests::{in1_harness_with_engine, in1_shutdown},
    graphic_copy_ui::tests::{clip, track},
    ix1_tests::{click_text, layout_text_position},
};
use kinewright_core::{ClipContent, ColorContext, Rational, SolidColor};
use kinewright_media::{
    FfmpegMediaEngine,
    owned_io::{ManifestFonts, PlaybackInputs, ReadAuthority},
    test_support::TempDirectory,
};

fn white() -> Document {
    let solid = ClipContent::Solid(SolidColor {
        r: 255,
        g: 255,
        b: 255,
    });
    Document {
        resolution: (64, 32),
        duration: TimeCode(4),
        fps: Rational::new(24, 1).unwrap(),
        color_context: ColorContext::hdr_rec2020(),
        tracks: vec![track(1, vec![clip(ClipId(1), solid, 0, 4)])],
        ..Document::default()
    }
}

fn click(app: &mut KinewrightApp, ctx: &egui::Context, label: &str) {
    let mut draw = |ui: &mut egui::Ui| app.show_color_qc_window(ui.ctx());
    let _ = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let painted = ctx.run_ui(egui::RawInput::default(), &mut draw);
    let at = layout_text_position(&painted, |text| text == label);
    click_text(ctx, at, egui::PointerButton::Primary, draw);
}

fn measure(app: &mut KinewrightApp, ctx: &egui::Context) -> String {
    click(app, ctx, "Measure current frame");
    assert!(app.color_qc.is_pending());
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.color_qc.is_pending() {
        assert!(Instant::now() < deadline);
        app.color_qc.poll(app.focused().revision);
        thread::sleep(Duration::from_millis(2));
    }
    draw(app, ctx);
    draw(app, ctx)
}

fn dialog(document: Document) -> (TempDirectory, KinewrightApp, egui::Context) {
    let root = TempDirectory::new("hdr-qc-dialog");
    let engine = Arc::new(
        FfmpegMediaEngine::new_with_paced_test_audio(
            FfmpegMediaEngine::test_gpu_context().unwrap(),
            root.path("engine"),
        )
        .unwrap(),
    );
    let (mut app, _engine) = in1_harness_with_engine(document, engine);
    let ctx = egui::Context::default();
    theme::install(&ctx);
    app.color_qc.open = true;
    (root, app, ctx)
}

#[test]
fn hdr_dialog_measures_delivery_light_only_on_request() {
    let mut document = white();
    document.color_context.management.preview.target_peak_nits = Some(500);
    let (_root, mut app, ctx) = dialog(document);
    app.color_qc.set_per_node(true);
    let before = serde_json::to_vec(&**app.focused().view()).unwrap();
    let revision = app.focused().revision;
    draw(&mut app, &ctx);
    assert!(draw(&mut app, &ctx).contains("Target 100 nits"));
    assert_eq!(app.color_qc.spawned_workers(), 0);
    let sdr = measure(&mut app, &ctx);
    assert!(sdr.contains("88.24 nits"), "{sdr}");
    assert!(sdr.contains("Frame estimate"), "{sdr}");
    assert!(!sdr.contains("Per node"));
    assert!(!sdr.contains("MaxCLL"));
    let current = app.color_qc.current_hdr().unwrap();
    assert_eq!(current.report.target.target_peak_nits, Some(100));
    assert_eq!(current.report.predicted_ycbcr.bit_depth, 8);
    assert_eq!(
        current.metadata.encoding,
        kinewright_core::HDR_WORKING_PROOF_ENCODING
    );
    assert_eq!(current.report.raster, (64, 32));
    assert!(current.metadata.render.full_resolution);
    let proof = app.working_proof_cache.cached_proof().unwrap();
    let mask_source =
        AnalysisColorQcSource::for_session(app.focused(), Arc::clone(&app.working_proof_cache));
    let mask = app
        .working_proof_cache
        .proof(
            &mask_source,
            Arc::clone(app.focused().view()),
            app.color_qc.proof_request.as_ref().unwrap().1.proof_key(),
        )
        .unwrap();
    assert!(Arc::ptr_eq(&proof, &mask));
    click(&mut app, &ctx, "YouTube HLG · 10-bit");
    assert!(app.color_qc.current_hdr().is_none());
    assert!(!app.color_qc.is_pending());
    let ready = draw(&mut app, &ctx);
    assert!(
        !ready.contains("Frame estimate") && ready.contains("Target 1000 nits"),
        "{ready}"
    );
    assert_eq!(app.color_qc.spawned_workers(), 1);
    let hlg = measure(&mut app, &ctx);
    assert!(hlg.contains("203.00 nits"), "{hlg}");
    assert!(
        hlg.contains("BT.2020 NCL") && hlg.contains("Skin unavailable"),
        "{hlg}"
    );
    let current = app.color_qc.current_hdr().unwrap();
    assert_eq!(current.report.target.target_peak_nits, Some(1_000));
    assert_eq!(current.report.predicted_ycbcr.bit_depth, 10);
    assert_eq!(
        current.report.predicted_ycbcr.cb.minimum_code_hundredths,
        51_200
    );
    assert_eq!(current.report.light_estimate.pixel_count, 2048);
    assert!(
        hlg.contains("Y′ 64–940") && hlg.contains("Cb/Cr 64–960"),
        "{hlg}"
    );
    assert!(app.color_qc.current().is_none());
    click(&mut app, &ctx, "SDR · 10-bit");
    assert!(app.color_qc.current_hdr().is_none());
    let ten = measure(&mut app, &ctx);
    assert!(
        ten.contains("BT.709") && ten.contains("88.24 nits"),
        "{ten}"
    );
    let current = app.color_qc.current_hdr().unwrap();
    assert_eq!(
        current.report.predicted_ycbcr.luma.minimum_code_hundredths,
        89_552
    );
    assert!(Arc::ptr_eq(
        &proof,
        &app.working_proof_cache.cached_proof().unwrap()
    ));
    assert!(app.color_qc.per_node());
    assert_eq!(app.color_qc.depth(), DeliveryEncodeDepth::Eight);
    assert_eq!(app.focused().revision, revision);
    assert_eq!(serde_json::to_vec(&**app.focused().view()).unwrap(), before);
    in1_shutdown(&mut app);
}

#[test]
fn sdr_still_uses_the_legacy_depth_proof_and_report() {
    let mut document = white();
    document.color_context = ColorContext::sdr_rec709();
    let (_root, mut app, ctx) = dialog(document);
    app.color_qc.set_depth(DeliveryEncodeDepth::Ten);
    assert_eq!(
        app.color_qc.hdr_settings(),
        (DeliveryLane::SdrFromHdr, DeliveryEncodeDepth::Ten)
    );
    let painted = measure(&mut app, &ctx);
    assert!(
        painted.contains(PER_NODE_TOGGLE_LABEL) && painted.contains("RANGE"),
        "{painted}"
    );
    assert!(!painted.contains("YouTube HLG") && app.color_qc.current_hdr().is_none());
    let current = app.color_qc.current().unwrap();
    assert_eq!(
        current.metadata.encoding,
        kinewright_core::WORKING_PROOF_ENCODING
    );
    assert_eq!(current.report.delivery_bit_depth, 10);
    assert_eq!(current.report.visible_pixel_count, 2048);
    assert_eq!(
        current
            .report
            .range
            .predicted_ycbcr
            .luma
            .minimum_code_hundredths,
        94_000
    );
    assert!(current.report.tags.is_some());
    in1_shutdown(&mut app);
}

fn draw(app: &mut KinewrightApp, ctx: &egui::Context) -> String {
    let output = ctx.run_ui(egui::RawInput::default(), |ui| {
        app.show_color_qc_window(ui.ctx());
    });
    theme::painted_text(&output).join("\n")
}

#[test]
fn hdr_graded_matte_intersects_the_roi_on_the_selected_frame() {
    use kinewright_core::{Effect, ParamValue};
    let target = MatteTarget::new(ClipId(1), EffectId(8));
    let mut document = white();
    document.tracks[0].clips[0].effects.push(Effect {
        id: target.effect,
        name: "primary_correction".into(),
        parameters: [
            ("matte_enabled".into(), ParamValue::Integer(1)),
            ("matte_window_count".into(), ParamValue::Integer(1)),
            ("exposure_milli_stops".into(), ParamValue::Integer(1_000)),
        ]
        .into(),
        enabled: true,
        enabled_curve: None,
        keyframes: BTreeMap::new(),
    });
    let (_root, mut app, ctx) = dialog(document);
    app.focused_mut().position = TimeCode(2);
    app.matte_overlay.report_expanded(target);
    let mut roi = ScopeRoi {
        right: 5000,
        ..ScopeRoi::full_frame()
    };
    assert!(app.color_scopes.set_roi(roi));
    click(&mut app, &ctx, "YouTube HLG · 10-bit");
    let painted = measure(&mut app, &ctx);
    let report = &app
        .color_qc
        .current_hdr()
        .unwrap_or_else(|| panic!("{painted}"))
        .report;
    assert_eq!(report.project_frame, 2);
    assert_eq!(
        report
            .region
            .matte_region
            .as_ref()
            .unwrap()
            .covered_pixel_count,
        512
    );
    assert_eq!(report.region.region_pixel_count, 256);
    assert!(
        painted.contains("256 px") && painted.contains("Matte · clip 1 · effect 8"),
        "{painted}"
    );
    let expected = 203.0 * 2.0_f64.powf(1.2);
    assert!(
        (report.light_estimate.mean_luminance_nits - expected).abs() < 0.5,
        "{painted}"
    );

    let (_, key) = app.color_qc.proof_request.as_ref().unwrap();
    let document = app.focused().view();
    let proof = app.working_proof_cache.cached_proof().unwrap();
    let matte = app
        .focused()
        .analysis()
        .matte_proof_for_document(Arc::clone(document), key.frame, target.clip, target.effect)
        .unwrap();
    for corrupt in [
        |proof: &mut kinewright_core::MatteProof| proof.metadata.effect = EffectId(9),
        |proof: &mut kinewright_core::MatteProof| proof.metadata.coverage_scale = 0,
        |proof: &mut kinewright_core::MatteProof| proof.metadata.render.full_resolution = false,
        |proof: &mut kinewright_core::MatteProof| proof.metadata.coverage_encoding.clear(),
        |proof: &mut kinewright_core::MatteProof| proof.metadata.raster_aspect_millionths += 1,
    ] {
        let mut bad = matte.clone();
        corrupt(&mut bad);
        assert!(hdr::estimate(document, *key, &proof, Some(bad)).is_err());
    }
    assert!(hdr::estimate(document, *key, &proof, None).is_err());

    roi.right = 1000;
    assert!(app.color_scopes.set_roi(roi));
    assert!(!draw(&mut app, &ctx).contains("Frame estimate"));
    let empty = measure(&mut app, &ctx);
    assert!(empty.contains("No pixels"), "{empty}");
    assert!(app.color_qc.current_hdr().is_none());
    in1_shutdown(&mut app);
}

#[test]
fn hdr_late_results_are_discarded_when_delivery_frame_or_admission_changes() {
    let (_root, mut app, ctx) = dialog(white());
    for change in 0..4 {
        click(&mut app, &ctx, "Measure current frame");
        let deadline = Instant::now() + Duration::from_secs(30);
        while app
            .color_qc
            .active
            .as_ref()
            .is_some_and(|worker| !worker.is_finished())
        {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        assert!(app.color_qc.is_pending());
        match change {
            0 => click(&mut app, &ctx, "YouTube HLG · 10-bit"),
            1 => app.focused_mut().position = TimeCode(1),
            2 => app.focused_mut().set_source_admission(
                kinewright_project::bundle::BundleWriteAdmission::new_document(),
            ),
            _ => app.color_qc.observe_context(1, 5, TimeCode(1)),
        }
        draw(&mut app, &ctx);
        assert!(!app.color_qc.is_pending());
        app.color_qc.poll(app.focused().revision);
        assert!(app.color_qc.current_hdr().is_none());
        assert!(app.color_qc.error().is_none());
    }

    let previous = app.working_proof_cache.cached_proof().unwrap();
    app.focused_mut()
        .set_source_admission(kinewright_project::bundle::BundleWriteAdmission::new_document());
    measure(&mut app, &ctx);
    assert!(!Arc::ptr_eq(
        &previous,
        &app.working_proof_cache.cached_proof().unwrap()
    ));
    app.focused().source_admission.revoke_legacy_media();
    let blocked = draw(&mut app, &ctx);
    assert!(
        blocked.contains("Media unavailable") && !blocked.contains("Frame estimate"),
        "{blocked}"
    );
    click(&mut app, &ctx, "Measure current frame");
    assert!(!app.color_qc.is_pending());
    in1_shutdown(&mut app);
}

#[test]
fn hdr_frame_rejects_proxies_wrong_labels_and_incompatible_lanes() {
    use kinewright_core::{
        HDR_WORKING_PROOF_ENCODING, LinearRgbaImage, MonitorProofMetadata, WORKING_PROOF_STAGE,
    };
    let mut document = white();
    document.resolution = (1, 1);
    let key = ColorQcKey {
        session_id: 1,
        revision: 0,
        frame: TimeCode(1),
        roi: None,
        matte: None,
        per_node: false,
        depth: DeliveryEncodeDepth::Eight,
        lane: None,
    };
    let proof = WorkingProof {
        image: LinearRgbaImage {
            width: 1,
            height: 1,
            pixels: vec![1.249_558_7, 0., 0., 1.],
        },
        metadata: WorkingProofMetadata {
            render: MonitorProofMetadata::test_double(),
            stage: WORKING_PROOF_STAGE.into(),
            encoding: HDR_WORKING_PROOF_ENCODING.into(),
            raster_aspect_millionths: 1_000_000,
        },
    };
    let sdr = hdr::estimate(&document, key, &proof, None).unwrap();
    assert_eq!(sdr.target.lane, DeliveryLane::SdrFromHdr);
    assert_eq!(sdr.working_gamut.out_of_gamut_pixel_count, 0);
    assert_eq!(sdr.output_gamut.out_of_gamut_pixel_count, 1);
    assert_eq!(sdr.gamut_compressed_pixels, 1);
    assert_eq!(sdr.predicted_ycbcr.luma.minimum_code_hundredths, 9802);
    let hlg = ColorQcKey {
        lane: Some(DeliveryLane::YoutubeHlg),
        ..key
    };
    assert!(hdr::estimate(&document, hlg, &proof, None).is_err());
    let preview = ColorQcKey {
        lane: Some(DeliveryLane::PreviewSdr),
        ..key
    };
    assert!(hdr::estimate(&document, preview, &proof, None).is_err());
    let hlg = ColorQcKey {
        depth: DeliveryEncodeDepth::Ten,
        ..hlg
    };
    let report = hdr::estimate(&document, hlg, &proof, None).unwrap();
    assert_eq!(report.predicted_ycbcr.luma.minimum_code_hundredths, 24_654);
    assert!((report.light_estimate.mean_max_rgb_nits - 203.).abs() < 0.001);
    assert!((report.light_estimate.mean_luminance_nits - 53.3281).abs() < 0.001);
    for invalidate in [
        |proof: &mut WorkingProof| proof.metadata.render.full_resolution = false,
        |proof: &mut WorkingProof| {
            proof.metadata.encoding = kinewright_core::WORKING_PROOF_ENCODING.into();
        },
        |proof: &mut WorkingProof| proof.metadata.stage.clear(),
        |proof: &mut WorkingProof| proof.image.pixels[0] = f32::NAN,
        |proof: &mut WorkingProof| proof.image.pixels.clear(),
    ] {
        let mut bad = proof.clone();
        invalidate(&mut bad);
        assert!(hdr::estimate(&document, key, &bad, None).is_err());
    }
    document.resolution = (2, 2);
    assert!(hdr::estimate(&document, key, &proof, None).is_err());
}

#[test]
fn studio_cache_hits_revalidate_on_the_worker_and_revoke_on_paint() {
    use crate::preview_ui::{QcMaskConditions, QcMaskStatus, QcMaskView};
    use kinewright_core::MediaSourceOrigin;

    let (_root, mut app, ctx) = dialog(white());
    let origin = MediaSourceOrigin::new_project();
    let allowed = Arc::new(AtomicBool::new(true));
    let ui_thread = thread::current().id();
    let authorized = Arc::clone(&allowed);
    let authority = ReadAuthority::new(
        origin.legacy_media().unwrap(),
        "hdr-qc".into(),
        Arc::new(move || {
            assert_ne!(
                ui_thread,
                thread::current().id(),
                "owner check during paint"
            );
            if authorized.load(Ordering::Acquire) {
                Ok(())
            } else {
                Err(MediaError::MediaAdmissionRequired)
            }
        }),
    );
    let document = Arc::clone(&app.focused().document);
    let inputs = thread::spawn(move || {
        solid_inputs(document)
            .with_read_authority(authority)
            .unwrap()
    })
    .join()
    .unwrap();
    app.focused_mut().studio.manual_inputs = Some(Arc::new(inputs));
    let measured = measure(&mut app, &ctx);
    assert!(measured.contains("88.24 nits"), "{measured}");
    let proof = app.working_proof_cache.cached_proof().unwrap();
    allowed.store(false, Ordering::Release);
    let key = mask_key(&app);
    app.qc_mask.set_view(QcMaskView::Clipping);
    program(&mut app, &ctx);
    drain_mask(&mut app);
    assert_eq!(
        app.qc_mask.status(key, QcMaskConditions::default()),
        QcMaskStatus::Unavailable(WorkerError::Media(MediaError::MediaAdmissionRequired))
    );
    app.qc_mask.set_view(QcMaskView::Off);
    let refused = measure(&mut app, &ctx);
    assert!(!refused.contains("Frame estimate"), "{refused}");
    assert_eq!(
        app.color_qc.error(),
        Some(&WorkerError::Media(MediaError::MediaAdmissionRequired))
    );

    allowed.store(true, Ordering::Release);
    assert!(measure(&mut app, &ctx).contains("Frame estimate"));
    assert!(Arc::ptr_eq(
        &proof,
        &app.working_proof_cache.cached_proof().unwrap()
    ));
    app.qc_mask.set_view(QcMaskView::Clipping);
    program(&mut app, &ctx);
    finish_mask(&mut app, &ctx);
    assert!(app.qc_mask.texture_for(key).is_some());
    origin.revoke_legacy_media();
    program(&mut app, &ctx);
    assert!(app.qc_mask.texture_for(key).is_none());
    assert!(!app.qc_mask.is_pending());
    let blocked = draw(&mut app, &ctx);
    assert!(
        !blocked.contains("Frame estimate") && blocked.contains("Media unavailable"),
        "{blocked}"
    );
    click(&mut app, &ctx, "Measure current frame");
    assert_eq!(app.color_qc.spawned_workers(), 3);
    let held = Arc::downgrade(&app.focused_mut().studio.manual_inputs.take().unwrap());
    assert!(held.upgrade().is_none());
    in1_shutdown(&mut app);
}

fn solid_inputs(document: Arc<Document>) -> PlaybackInputs {
    PlaybackInputs::admit(
        document,
        BTreeMap::new(),
        Arc::default(),
        Arc::new(()),
        ManifestFonts::bind([]),
    )
    .unwrap()
}

fn studio_dialog(document: Document) -> (TempDirectory, KinewrightApp, egui::Context) {
    let (root, mut app, ctx) = dialog(document);
    let inputs = solid_inputs(Arc::clone(&app.focused().document));
    app.focused_mut().studio.manual_inputs = Some(Arc::new(inputs));
    (root, app, ctx)
}

fn program(app: &mut KinewrightApp, ctx: &egui::Context) {
    let _ = ctx.run_ui(egui::RawInput::default(), |ui| app.program_viewer(ui, 200.));
}

#[test]
fn frozen_selection_withholds_manual_qc_in_both_working_spaces() {
    let fixtures = crate::studio::tests::fixtures();
    for context in [ColorContext::hdr_rec2020(), ColorContext::sdr_rec709()] {
        let (_root, mut app, ctx) = studio_dialog(Document {
            color_context: context,
            ..white()
        });
        let revision = app.focused().revision;
        measure(&mut app, &ctx);
        assert!(app.color_qc.current.is_some());
        app.install_studio_context(Arc::clone(&fixtures.contexts[0]))
            .unwrap();
        let shown = draw(&mut app, &ctx);
        assert!(app.color_qc.current.is_none(), "{shown}");
        click(&mut app, &ctx, "Measure current frame");
        let session = app.focused();
        app.request_color_qc_measurement(
            session.screen_id(),
            revision.0,
            session.position,
            None,
            None,
        );
        assert_eq!(app.color_qc.spawned_workers(), 1);
        app.return_to_current_edit();
        assert_eq!(revision, app.focused().revision);
        measure(&mut app, &ctx);
        assert!(app.color_qc.current.is_some());
        in1_shutdown(&mut app);
    }
}

#[test]
fn frozen_selection_retires_undrained_qc_and_mask_even_with_dialog_closed() {
    use crate::preview_ui::{QcMaskConditions, QcMaskStatus, QcMaskView};

    let fixtures = crate::studio::tests::fixtures();
    let (_root, mut app, ctx) = studio_dialog(white());
    let key = mask_key(&app);
    click(&mut app, &ctx, "Measure current frame");
    app.color_qc.open = false;
    app.qc_mask.set_view(QcMaskView::Clipping);
    program(&mut app, &ctx);
    let deadline = Instant::now() + Duration::from_secs(30);
    while !app.color_qc.active.as_ref().unwrap().is_finished() {
        assert!(Instant::now() < deadline);
        thread::sleep(Duration::from_millis(2));
    }
    assert!(app.color_qc.is_pending() && app.qc_mask.is_pending());
    app.install_studio_context(Arc::clone(&fixtures.contexts[0]))
        .unwrap();
    draw(&mut app, &ctx);
    assert!(!app.qc_mask.is_pending());
    assert!(!app.color_qc.is_pending());
    app.return_to_current_edit();
    let revision = app.focused().revision;
    assert_eq!(revision.0, key.revision);
    app.color_qc.poll(revision);
    app.qc_mask.poll(revision);
    app.color_qc.open = true;
    assert!(!draw(&mut app, &ctx).contains("Frame estimate"));
    assert_ne!(
        app.qc_mask.status(key, QcMaskConditions::default()),
        QcMaskStatus::Ready
    );
    assert!(measure(&mut app, &ctx).contains("Frame estimate"));
    in1_shutdown(&mut app);
}

fn mask_key(app: &KinewrightApp) -> crate::preview_ui::QcMaskKey {
    let session = app.focused();
    crate::preview_ui::QcMaskKey {
        session_id: session.screen_id(),
        revision: session.revision.0,
        frame: session.position,
    }
}

fn drain_mask(app: &mut KinewrightApp) {
    let deadline = Instant::now() + Duration::from_secs(30);
    while app.qc_mask.is_pending() {
        assert!(Instant::now() < deadline);
        app.qc_mask.poll(app.focused().revision);
        thread::sleep(Duration::from_millis(2));
    }
}

fn finish_mask(app: &mut KinewrightApp, ctx: &egui::Context) -> (String, Vec<[u8; 4]>) {
    drain_mask(app);
    let output = ctx.run_ui(egui::RawInput::default(), |ui| app.program_viewer(ui, 200.));
    let text = theme::painted_text(&output).join(" ");
    let texture = app
        .qc_mask
        .texture_for(mask_key(app))
        .unwrap_or_else(|| panic!("{text}"));
    let (_, upload) = output
        .textures_delta
        .set
        .iter()
        .find(|(id, _)| *id == texture.id())
        .expect("fresh mask");
    let egui::ImageData::Color(image) = &upload.image;
    (
        text,
        image.pixels.iter().map(egui::Color32::to_array).collect(),
    )
}

#[test]
fn hdr_mask_uses_the_working_gamut_and_selected_delivery_clips() {
    use crate::preview_ui::{QC_MASK_OVER_RANGE_COLOR, QC_MASK_UNDER_RANGE_COLOR, QcMaskView};
    let (_root, mut app, ctx) = dialog(white());
    let document = Arc::clone(app.focused().view());
    let source = hdr::Source::for_session(app.focused());
    let mask = mask_key(&app);
    let key = WorkingProofKey {
        session_id: mask.session_id,
        revision: mask.revision,
        frame: mask.frame,
    };
    app.working_proof_cache
        .proof_with(key, Some(&source), || {
            let mut proof = app
                .focused()
                .analysis()
                .working_proof_for_document(document, key.frame)?;
            proof.image.pixels[..16].copy_from_slice(&[
                2., 2., 2., 1., 5., 5., 5., 1., -0.1, 0.5, 0.5, 1., 1.25, 0., 0., 1.,
            ]);
            Ok(proof)
        })
        .unwrap();
    app.qc_mask.set_view(QcMaskView::Clipping);
    for (lane, clips) in [("SDR · 8-bit", 1), ("YouTube HLG · 10-bit", 0)] {
        click(&mut app, &ctx, lane);
        measure(&mut app, &ctx);
        let report = &app.color_qc.current_hdr().unwrap().report;
        assert_eq!(report.eetf_clipped_pixels, clips);
        assert_eq!(report.working_gamut.out_of_gamut_pixel_count, 1);
        program(&mut app, &ctx);
        assert!(app.qc_mask.texture_for(mask).is_none());
        let (labels, pixels) = finish_mask(&mut app, &ctx);
        assert_eq!(
            pixels[0][0], pixels[0][1],
            "legal HDR highlight {:?}",
            pixels[0]
        );
        assert_eq!(pixels[2], QC_MASK_UNDER_RANGE_COLOR);
        assert_eq!(pixels[3][0], pixels[3][1]);
        assert_eq!(pixels[1] == QC_MASK_OVER_RANGE_COLOR, clips == 1);
        assert!(
            labels.contains(if clips == 1 {
                "SDR EETF clips"
            } else {
                "HLG EETF clips"
            }),
            "{labels}"
        );
        assert!(
            !labels.contains("SDR preview") && !labels.contains("Rec.709 gamut"),
            "{labels}"
        );
    }
    in1_shutdown(&mut app);
}

#[test]
fn hdr_qc_keeps_the_whole_grade_count_when_the_mask_renders_first() {
    use kinewright_core::{Effect, ParamValue};
    let mut document = white();
    document.tracks[0].clips[0].effects.push(Effect {
        id: EffectId(9),
        name: "primary_correction".into(),
        enabled: true,
        enabled_curve: None,
        parameters: [("exposure_milli_stops".into(), ParamValue::Integer(1000))].into(),
        keyframes: BTreeMap::new(),
    });
    let (_root, mut app, ctx) = dialog(document);
    app.focused_mut().position = TimeCode(2);
    let roi = ScopeRoi {
        right: 5000,
        bottom: 5000,
        ..ScopeRoi::full_frame()
    };
    assert!(app.color_scopes.set_roi(roi));
    click(&mut app, &ctx, "YouTube HLG · 10-bit");
    let source =
        AnalysisColorQcSource::for_session(app.focused(), Arc::clone(&app.working_proof_cache));
    let rendered = app
        .working_proof_cache
        .proof(
            &source,
            Arc::clone(app.focused().view()),
            WorkingProofKey {
                session_id: app.focused().screen_id(),
                revision: app.focused().revision.0,
                frame: TimeCode(2),
            },
        )
        .unwrap();
    let painted = measure(&mut app, &ctx);
    assert!(Arc::ptr_eq(
        &rendered,
        &app.working_proof_cache.cached_proof().unwrap()
    ));
    let report = &app.color_qc.current_hdr().unwrap().report;
    assert_eq!(report.light_estimate.pixel_count, 512);
    assert!((report.light_estimate.mean_max_rgb_nits - 466.37).abs() < 0.1);
    assert!(painted.contains("Primary · clip 1 · effect 9"), "{painted}");
    assert!(
        painted.contains("Above 2048")
            && painted.contains("Below 0")
            && painted.contains("Outside 2048 / 2048"),
        "{painted}"
    );
    in1_shutdown(&mut app);
}

#[test]
fn hdr_qc_displays_only_a_complete_matching_programme_after_export() {
    use kinewright_core::{ColorDescription, DeliveryProfile, ExportCancellation};
    let (root, mut app, ctx) = dialog(white());
    click(&mut app, &ctx, "YouTube HLG · 10-bit");
    let first = measure(&mut app, &ctx);
    assert!(!first.contains("MaxCLL"));
    let document = Arc::clone(app.focused().view());
    let mut settings = DeliveryProfile::SourceMaster.export_settings(
        &document,
        DeliveryEncodeDepth::Ten,
        ExportCancellation::default(),
    );
    settings.delivery_color = ColorDescription::youtube_hlg();
    let (tx, _rx) = crossbeam_channel::unbounded();
    let light = app
        .focused()
        .media()
        .exporter
        .export_document_reporting(document, &root.path("saved-hlg.mp4"), settings, tx)
        .unwrap()
        .programme_light
        .unwrap();
    assert!(light.complete);
    assert_eq!(light.frames_measured, 4);
    let hlg = measure(&mut app, &ctx);
    assert!(
        hlg.contains("Frame estimate") && hlg.contains("Programme · 4 frames"),
        "{hlg}"
    );
    assert!(
        hlg.contains("MaxCLL 203.00 nits") && hlg.contains("MaxFALL 203.00 nits"),
        "{hlg}"
    );
    click(&mut app, &ctx, "SDR · 10-bit");
    let sdr = measure(&mut app, &ctx);
    assert!(
        sdr.contains("88.24 nits") && !sdr.contains("MaxCLL"),
        "{sdr}"
    );
    in1_shutdown(&mut app);
}

#[test]
fn pq_input_clipping_survives_a_cached_mask_and_sdr_attribution() {
    use kinewright_media::test_support::{GeneratedMedia, single_clip_document};

    let root = TempDirectory::new("pq-input-qc");
    let engine = FfmpegMediaEngine::new_with_paced_test_audio(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        root.path("engine"),
    )
    .unwrap()
    .into_legacy_fixture();
    let clip = GeneratedMedia::pq_highlight();
    let asset = engine.probe(clip.path()).unwrap();
    let mut document = single_clip_document(asset);
    document.resolution = (32, 18);
    let (_root, mut app, ctx) = dialog(document);
    app.focused_mut().position = TimeCode(2);
    assert!(app.color_scopes.set_roi(ScopeRoi {
        right: 5000,
        ..ScopeRoi::full_frame()
    }));
    let source =
        AnalysisColorQcSource::for_session(app.focused(), Arc::clone(&app.working_proof_cache));
    let rendered = app
        .working_proof_cache
        .proof(
            &source,
            Arc::clone(app.focused().view()),
            WorkingProofKey {
                session_id: app.focused().screen_id(),
                revision: app.focused().revision.0,
                frame: TimeCode(2),
            },
        )
        .unwrap();
    for nodes in [true, false] {
        app.color_qc.set_per_node(nodes);
        let painted = measure(&mut app, &ctx);
        let report = &app.color_qc.current().unwrap().report;
        assert_eq!(report.visible_pixel_count, 16 * 18);
        assert!(!report.input_transforms_truncated);
        assert_eq!(report.nodes.is_some(), nodes);
        assert!(Arc::ptr_eq(
            &rendered,
            &app.working_proof_cache.cached_proof().unwrap()
        ));
        assert!(
            painted.contains("HDR INPUTS") && painted.contains("Clipped channels 6912 / 6912"),
            "{painted}"
        );
    }
    in1_shutdown(&mut app);
}

#[test]
fn studio_sdr_qc_retires_current_and_undrained_reports_on_revocation() {
    use kinewright_core::MediaSourceOrigin;
    for pending in [false, true] {
        let mut doc = white();
        doc.color_context = ColorContext::sdr_rec709();
        let (_root, mut app, ctx) = dialog(doc);
        let origin = MediaSourceOrigin::new_project();
        let ui_thread = thread::current().id();
        let authority = ReadAuthority::new(
            origin.legacy_media().unwrap(),
            "sdr-qc".into(),
            Arc::new(move || {
                assert_ne!(ui_thread, thread::current().id(), "owner check on paint");
                Ok(())
            }),
        );
        let document = Arc::clone(&app.focused().document);
        let inputs = thread::spawn(move || {
            solid_inputs(document)
                .with_read_authority(authority)
                .unwrap()
        })
        .join()
        .unwrap();
        app.focused_mut().studio.manual_inputs = Some(Arc::new(inputs));
        let revision = app.focused().revision;
        measure(&mut app, &ctx);
        assert!(app.color_qc.current().is_some());
        if pending {
            app.color_qc.set_per_node(true);
            click(&mut app, &ctx, "Measure current frame");
            let deadline = Instant::now() + Duration::from_secs(30);
            while !app.color_qc.active.as_ref().unwrap().is_finished() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
            }
            assert!(app.color_qc.is_pending());
        }
        app.color_qc.open = false;
        origin.revoke_legacy_media();
        app.color_qc.poll(revision);
        draw(&mut app, &ctx);
        assert!(app.color_qc.current().is_none(), "pending={pending}");
        assert!(!app.color_qc.is_pending());
        app.color_qc.open = true;
        draw(&mut app, &ctx);
        assert!(app.color_qc.current().is_none());
        assert_eq!(app.focused().revision, revision);
        in1_shutdown(&mut app);
    }
}

#[test]
fn pq_input_clipping_discloses_the_source_limit_in_the_dialog() {
    use kinewright_media::test_support::{GeneratedMedia, pq_highlight_stack};
    let root = TempDirectory::new("pq-stacked-qc");
    let media = FfmpegMediaEngine::new_with_paced_test_audio(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        root.path("engine"),
    )
    .unwrap()
    .into_legacy_fixture();
    let clip = GeneratedMedia::pq_highlight();
    let document = pq_highlight_stack(media.probe(clip.path()).unwrap());
    let (_root, mut app, ctx) = dialog(document);
    app.focused_mut().position = TimeCode(2);
    let painted = measure(&mut app, &ctx);
    let report = &app.color_qc.current().unwrap().report;
    assert_eq!(report.input_transforms.len(), 64);
    assert!(report.input_transforms_truncated);
    assert!(
        painted.contains("Partial list · 64 source frames"),
        "{painted}"
    );
    in1_shutdown(&mut app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_request_replaces_a_parked_one_even_after_the_worker_returns() {
        let mut state = ColorQcState::default();
        let (started, ack) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let key = ColorQcKey {
            session_id: 1,
            revision: 0,
            frame: TimeCode(1),
            roi: None,
            matte: None,
            per_node: false,
            depth: DeliveryEncodeDepth::Eight,
            lane: Some(DeliveryLane::SdrFromHdr),
        };
        state.enqueue(key, move |_| {
            started.send(()).unwrap();
            gate.recv().unwrap();
            Err(MediaError::Cancelled.into())
        });
        ack.recv_timeout(Duration::from_secs(2)).unwrap();
        state.enqueue(key, |_| panic!("superseded request ran"));
        release.send(()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        while !state.active.as_ref().unwrap().is_finished() {
            assert!(Instant::now() < deadline);
            thread::yield_now();
        }
        state.enqueue(key, |_| Err(MediaError::NotImplemented.into()));
        while state.is_pending() || state.active.is_some() {
            assert!(Instant::now() < deadline);
            state.poll(TimelineRevision::default());
            thread::yield_now();
        }
        assert!(state.queued.is_none());
        assert_eq!(
            state.error(),
            Some(&WorkerError::Media(MediaError::NotImplemented))
        );
        assert_eq!(state.spawned_workers(), 2);
    }

    #[test]
    fn studio_mask_joins_the_inflight_working_proof_and_rebinds_on_renewal() {
        use crate::preview_ui::{QC_MASK_UNDER_RANGE_COLOR, QcMaskView};
        use kinewright_core::MediaSourceOrigin;

        let (_root, mut app, ctx) = dialog(white());
        let document = Arc::clone(app.focused().view());
        let origin = MediaSourceOrigin::new_project();
        let (read, reads) = mpsc::channel();
        let authority = ReadAuthority::new(
            origin.legacy_media().unwrap(),
            "mask".into(),
            Arc::new(move || {
                read.send(()).unwrap();
                Ok(())
            }),
        );
        let inputs = solid_inputs(Arc::clone(&document))
            .with_read_authority(authority)
            .unwrap();
        app.focused_mut().studio.manual_inputs = Some(Arc::new(inputs));
        let cache = Arc::clone(&app.working_proof_cache);
        let binding = hdr::Source::for_session(app.focused());
        let key = mask_key(&app);
        let frame = WorkingProofKey {
            session_id: key.session_id,
            revision: key.revision,
            frame: key.frame,
        };
        let analysis = app.focused().analysis();
        let (started, running) = mpsc::channel();
        let (release, resume) = mpsc::channel();
        let producer = thread::spawn(move || {
            cache
                .proof_with(frame, Some(&binding), || {
                    let mut proof = analysis.working_proof_for_document(document, frame.frame)?;
                    proof.image.pixels[0] = -0.5;
                    started.send(()).unwrap();
                    resume.recv_timeout(Duration::from_secs(10)).unwrap();
                    Ok(proof)
                })
                .unwrap()
        });
        running.recv_timeout(Duration::from_secs(30)).unwrap();
        // Only the mask can request access while the producer is parked.
        for () in reads.try_iter() {}
        app.qc_mask.set_view(QcMaskView::Clipping);
        program(&mut app, &ctx);
        assert!(app.qc_mask.is_pending());
        reads.recv_timeout(Duration::from_secs(5)).unwrap();
        release.send(()).unwrap();
        let proof = producer.join().unwrap();
        let (_, pixels) = finish_mask(&mut app, &ctx);
        assert_eq!(pixels[0], QC_MASK_UNDER_RANGE_COLOR);
        assert_ne!(pixels[1], QC_MASK_UNDER_RANGE_COLOR);
        measure(&mut app, &ctx);
        assert_eq!(
            app.color_qc
                .current_hdr()
                .unwrap()
                .report
                .working_gamut
                .out_of_gamut_pixel_count,
            1
        );
        assert!(Arc::ptr_eq(
            &proof,
            &app.working_proof_cache.cached_proof().unwrap()
        ));

        let inputs = solid_inputs(Arc::clone(app.focused().view()));
        app.focused_mut().studio.manual_inputs = Some(Arc::new(inputs));
        program(&mut app, &ctx);
        assert!(app.qc_mask.texture_for(key).is_none());
        let (_, renewed) = finish_mask(&mut app, &ctx);
        assert_ne!(renewed[0], QC_MASK_UNDER_RANGE_COLOR);
        assert!(!Arc::ptr_eq(
            &proof,
            &app.working_proof_cache.cached_proof().unwrap()
        ));
        in1_shutdown(&mut app);
    }

    #[test]
    fn switching_delivery_retires_the_inflight_source_fingerprint() {
        let mut state = ColorQcState::default();
        let (started, ack) = mpsc::channel();
        let (release, gate) = mpsc::channel();
        let key = ColorQcKey {
            session_id: 1,
            revision: 0,
            frame: TimeCode(1),
            roi: None,
            matte: None,
            per_node: false,
            depth: DeliveryEncodeDepth::Ten,
            lane: Some(DeliveryLane::YoutubeHlg),
        };
        state.enqueue(key, move |cancelled| {
            let settings = hdr::programme_settings(&white(), key, cancelled);
            started.send(settings.cancellation).unwrap();
            let _ = gate.recv_timeout(Duration::from_secs(5));
            Err(MediaError::Cancelled.into())
        });
        let lookup = ack.recv_timeout(Duration::from_secs(3)).unwrap();
        assert!(!lookup.is_cancelled());
        let replacement = ColorQcKey {
            lane: Some(DeliveryLane::SdrFromHdr),
            ..key
        };
        state.enqueue(replacement, |_| Err(MediaError::NotImplemented.into()));
        let stopped_before_worker_returned = lookup.is_cancelled();
        release.send(()).unwrap();
        assert!(stopped_before_worker_returned);
    }
}
