use super::*;
use kinewright_core::{ColorContext, Operation, SolidColor, Track, TrackId, TrackKind};

fn solids() -> Document {
    let mut document = Document {
        color_context: ColorContext::hdr_rec2020(),
        resolution: (64, 32),
        ..Document::default()
    };
    let reference = &mut document.color_context.management.working_reference;
    reference.reference_white_nits = 320;
    reference.peak_nits = 2000;
    Operation::AddTrack {
        track: Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        },
    }
    .apply(&mut document)
    .unwrap();
    for (start, value) in [(0, 255), (4, 0)] {
        Operation::AddSolidClip {
            track: TrackId(1),
            timeline_start: TimeCode(start),
            duration: TimeCode(4),
            color: SolidColor {
                r: value,
                g: value,
                b: value,
            },
        }
        .apply(&mut document)
        .unwrap();
    }
    document.validate().unwrap();
    document
}

fn sample(panel: &mut Panel) -> String {
    panel.press("Sample current frame");
    panel.settle();
    let painted = crate::theme::painted_text(&panel.draw(vec![])).join(" ");
    assert!(panel.app.color_scopes.error.is_none(), "{painted}");
    painted
}

#[test]
fn hdr_white_and_signed_comparison_use_project_nits() {
    let document = solids();
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    let white = sample(&mut panel);
    assert!(white.contains("320.0"), "{white}");
    assert!(white.contains("White 320 nits"), "{white}");
    assert!(white.contains("Peak 2000 nits"), "{white}");
    assert!(!white.contains("monitoring") && !white.contains("Vectorscope"));
    panel.press("Capture reference shot");
    panel.seek(4, 2);
    let black = sample(&mut panel);
    assert!(black.contains("Y -320.0 nits"), "{black}");
    assert_eq!(*panel.app.focused().document, document);
}

#[test]
fn hdr_reference_cannot_trigger_bt709_match() {
    let (mut document, _files) = two_shots(Cc7Camera::B);
    document.color_context = ColorContext::hdr_rec2020();
    let mut panel = Panel::new(document.clone());
    panel.seek(0, 1);
    sample(&mut panel);
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    panel.seek(60, 2);
    let before = panel.app.color_scopes.spawned_workers;
    panel.press("Match to reference");
    assert_eq!(panel.app.color_scopes.spawned_workers, before);
    let painted = crate::theme::painted_text(&panel.draw(vec![])).join(" ");
    assert!(painted.contains("SDR only"), "{painted}");
    assert_eq!(*panel.app.focused().document, document);
}

#[test]
fn hdr_matte_intersects_the_roi_and_refuses_empty_regions() {
    use kinewright_core::{Effect, EffectId, ParamValue};
    let (mut document, _files) = two_shots(Cc7Camera::B);
    document.color_context = ColorContext::hdr_rec2020();
    let count = document.resolution.0 * document.resolution.1;
    let target = MatteTarget::new(ClipId(1), EffectId(8));
    document.tracks[0].clips[0].effects.push(Effect {
        id: target.effect,
        name: "primary_correction".into(),
        enabled: true,
        enabled_curve: None,
        parameters: [
            ("matte_enabled".into(), ParamValue::Integer(1)),
            ("matte_window_count".into(), ParamValue::Integer(1)),
            ("exposure_milli_stops".into(), ParamValue::Integer(500)),
        ]
        .into(),
        keyframes: std::collections::BTreeMap::new(),
    });
    let mut panel = Panel::new(document);
    panel.seek(0, 1);
    panel.app.matte_overlay.report_expanded(target);
    panel.press("Matte-scoped");
    let mut roi = ScopeRoi {
        right: 5000,
        ..ScopeRoi::full_frame()
    };
    assert!(panel.app.color_scopes.set_roi(roi));
    let painted = sample(&mut panel);
    assert!(
        painted.contains(&format!("{} px sampled", count / 8)),
        "{painted}"
    );
    assert!(
        painted.contains(&format!("{} px covered", count / 4)),
        "{painted}"
    );
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    roi.right = 1000;
    assert!(panel.app.color_scopes.set_roi(roi));
    assert!(!panel.app.color_scopes.has_reference());
    panel.press("Sample current frame");
    panel.settle();
    assert!(panel.app.color_scopes.error.is_some());
    assert!(!panel.app.color_scopes.capture_reference());
}

#[test]
fn hdr_evidence_survives_a_preview_brightness_change_only_after_resampling() {
    fn monitor(panel: &Panel) -> RgbaImage {
        let session = panel.app.focused();
        session
            .analysis()
            .monitor_proof_for_document(Arc::clone(session.view()), session.position)
            .unwrap()
            .image
    }
    let mut panel = Panel::new(solids());
    panel.seek(0, 1);
    let first = monitor(&panel);
    sample(&mut panel);
    let measured = panel.app.color_scopes.hdr.current.clone().unwrap();
    panel.press("Capture reference shot");
    let mut color_context = panel.app.focused().document.color_context.clone();
    color_context.management.preview.target_peak_nits = Some(500);
    panel
        .app
        .send_operation(Operation::SetColorContext { color_context });
    panel.settle();
    panel.draw(vec![]);
    assert_ne!(monitor(&panel), first);
    assert!(panel.app.color_scopes.hdr.current.is_none());
    assert!(panel.app.color_scopes.has_reference());
    sample(&mut panel);
    let after = panel.app.color_scopes.hdr.current.as_ref().unwrap();
    assert_eq!(after.evidence, measured.evidence);
    assert_ne!(after.key.revision, measured.key.revision);
    let mut color_context = panel.app.focused().document.color_context.clone();
    color_context.management.working_reference.peak_nits = 1200;
    panel
        .app
        .send_operation(Operation::SetColorContext { color_context });
    panel.settle();
    let changed = sample(&mut panel);
    assert!(changed.contains("Different peak"), "{changed}");
    assert!(!changed.contains("CURRENT − REFERENCE"));
}

#[test]
fn hdr_late_samples_cannot_follow_the_playhead_source_or_timeline() {
    let mut panel = Panel::new(solids());
    panel.seek(0, 1);
    for changed in [0, 1, 2] {
        panel.press("Sample current frame");
        let deadline = Instant::now() + Duration::from_secs(30);
        while panel.app.color_scopes.worker_is_running() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        assert!(panel.app.color_scopes.is_pending());
        match changed {
            0 => panel.seek(4, 2),
            1 => panel.app.focused_mut().set_source_admission(
                kinewright_project::bundle::BundleWriteAdmission::new_document(),
            ),
            _ => panel.app.color_scopes.observe_context(
                (1, kinewright_core::CompositeId(1_u64 << 32)),
                0,
                TimeCode(4),
            ),
        }
        panel.draw(vec![]);
        assert!(!panel.app.color_scopes.is_pending());
        assert!(panel.app.color_scopes.error.is_none());
        assert!(!panel.app.color_scopes.capture_reference());
    }
    sample(&mut panel);
    assert!(panel.app.color_scopes.capture_reference());
    panel
        .app
        .focused_mut()
        .set_source_admission(kinewright_project::bundle::BundleWriteAdmission::new_document());
    panel.draw(vec![]);
    assert!(!panel.app.color_scopes.has_reference());
    assert!(!panel.app.color_scopes.capture_reference());
}

#[test]
fn hdr_views_label_the_raster_without_sampling_on_paint() {
    let mut panel = Panel::new(solids());
    panel.seek(0, 1);
    panel.app.color_scopes.set_kind(ScopeKind::Vectorscope);
    assert_eq!(panel.app.color_scopes.spawned_workers, 0);
    sample(&mut panel);
    panel.press("Capture reference shot");
    panel.seek(4, 2);
    sample(&mut panel);
    for (label, lanes) in [("Waveform", 1), ("RGB parade", 3), ("Histogram", 4)] {
        panel.press(label);
        assert_eq!(panel.app.color_scopes.kind.label(), label);
        for width in [320.0, 832.0] {
            let area = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::vec2(width, 1200.0));
            let painted = panel.ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(area),
                    ..Default::default()
                },
                |ui| panel.app.color_scopes_panel(ui),
            );
            let text = crate::theme::painted_text(&painted);
            for tick in ["nits", "≥12k", "320", "2000", "<0.01", "<0"] {
                assert!(
                    text.iter().any(|s| s == tick),
                    "{label} missing {tick}: {text:?}"
                );
            }
            for channel in ["R", "G", "B", "Y"] {
                assert!(text.contains(&format!("{channel} -320.0 nits")), "{text:?}");
            }
            let traces = painted.shapes.iter().filter(|shape| {
                matches!(&shape.shape, egui::Shape::Mesh(mesh) if !mesh.vertices.is_empty())
            });
            assert_eq!(traces.count(), lanes, "{label} at {width}");
            for shape in painted.shapes {
                if let egui::Shape::Text(text) = shape.shape {
                    assert!(
                        area.expand(2.0).contains_rect(text.visual_bounding_rect()),
                        "{label} {width} {:?} {:?}",
                        text.galley.text(),
                        text.visual_bounding_rect()
                    );
                }
            }
        }
    }
    assert_eq!(panel.app.color_scopes.spawned_workers, 2);
}

#[test]
fn hdr_worker_rejects_proxy_wrong_stage_encoding_and_matte_identity() {
    use super::super::hdr::measure as measure_proof;
    use kinewright_core::{
        EffectId, MATTE_COVERAGE_ENCODING, MATTE_COVERAGE_SCALE, MatteProof, MatteProofMetadata,
    };
    let document = solids();
    let panel = Panel::new(document.clone());
    let proof = panel
        .app
        .focused()
        .analysis()
        .working_proof_for_document(Arc::clone(panel.app.focused().view()), TimeCode::ZERO)
        .unwrap();
    let key = ScopeRequestKey {
        screen: (1, kinewright_core::MAIN_TIMELINE),
        revision: 0,
        frame: TimeCode::ZERO,
        roi: ScopeRoi::full_frame(),
    };
    let measure = |proof: &kinewright_core::WorkingProof| {
        measure_proof(&document, key, None, proof.clone(), None)
    };
    assert!(measure(&proof).is_ok());
    let mut wrong = proof.clone();
    wrong.metadata.render.full_resolution = false;
    assert_eq!(measure(&wrong).unwrap_err().field(), "full_resolution");
    wrong = proof.clone();
    wrong.metadata.encoding = kinewright_core::WORKING_PROOF_ENCODING.into();
    assert_eq!(measure(&wrong).unwrap_err().field(), "encoding");
    wrong = proof.clone();
    wrong.metadata.stage = "monitoring_post_composite".into();
    assert_eq!(measure(&wrong).unwrap_err().field(), "stage");
    wrong = proof.clone();
    wrong.image.pixels[0] = f32::NAN;
    assert_eq!(measure(&wrong).unwrap_err().field(), "pixels");
    assert_eq!(
        measure_proof(
            &Document {
                resolution: (128, 64),
                ..document.clone()
            },
            key,
            None,
            proof.clone(),
            None
        )
        .unwrap_err()
        .field(),
        "source_resolution"
    );
    let matte = MatteProof {
        coverage: RgbaImage {
            width: 64,
            height: 32,
            pixels: vec![255; 64 * 32 * 4],
        },
        metadata: MatteProofMetadata {
            render: proof.metadata.render.clone(),
            clip: ClipId(1),
            effect: EffectId(2),
            node_kind: "primary_correction".into(),
            coverage_encoding: MATTE_COVERAGE_ENCODING.into(),
            coverage_scale: MATTE_COVERAGE_SCALE,
            raster_aspect_millionths: proof.metadata.raster_aspect_millionths,
            matte_enabled: true,
            window_count: 1,
            qualifier_enabled: false,
        },
    };
    let target = Some(MatteTarget::new(ClipId(1), EffectId(8)));
    assert_eq!(
        measure_proof(&document, key, target, proof, Some(&matte))
            .unwrap_err()
            .field(),
        "matte_region.effect"
    );
}

#[test]
fn hdr_plots_keep_project_white_overflow_and_negative_light_distinct() {
    use kinewright_core::{
        HDR_WORKING_PROOF_ENCODING, LinearRgbaImage, MonitorProofMetadata, WORKING_PROOF_STAGE,
        WorkingProof, WorkingProofMetadata,
    };
    let mut document = solids();
    document.resolution = (4, 1);
    let proof = WorkingProof {
        metadata: WorkingProofMetadata {
            render: MonitorProofMetadata::test_double(),
            stage: WORKING_PROOF_STAGE.to_owned(),
            encoding: HDR_WORKING_PROOF_ENCODING.to_owned(),
            raster_aspect_millionths: 4_000_000,
        },
        image: LinearRgbaImage {
            width: 4,
            height: 1,
            pixels: [-1.0, 0.0, 1.0, 32.0]
                .into_iter()
                .flat_map(|v| [v, v, v, 1.0])
                .collect(),
        },
    };
    let key = ScopeRequestKey {
        screen: (1, kinewright_core::MAIN_TIMELINE),
        revision: 0,
        frame: TimeCode::ZERO,
        roi: ScopeRoi::full_frame(),
    };
    let sample = super::super::hdr::measure(&document, key, None, proof, None).unwrap();
    let evidence = &sample.evidence;
    let stats = evidence.statistics.luma;
    assert_eq!(stats.negative_count, 1);
    assert!(stats.min_nits < 0.0 && stats.max_nits > 12_000.0);
    for bin in [0, 189, 256] {
        assert_eq!(evidence.histograms.luma[bin], 1);
    }
    let grids = evidence.grids.as_ref().unwrap();
    let stride = usize::from(grids.waveform.columns);
    for (i, row) in [257, 256, 67, 0].into_iter().enumerate() {
        let cell = row * stride + i * stride / 4;
        assert_eq!(grids.waveform.density[cell], 1);
        assert_eq!(grids.parade.red.density[cell], 1);
        assert_eq!(grids.parade.green.density[cell], 1);
        assert_eq!(grids.parade.blue.density[cell], 1);
    }
}

#[test]
fn hdr_resampling_reads_the_source_again_at_the_same_revision() {
    let (mut document, files) = two_shots(Cc7Camera::B);
    document.color_context = ColorContext::hdr_rec2020();
    let mut panel = Panel::new(document);
    panel.seek(0, 1);
    sample(&mut panel);
    let original = panel.app.color_scopes.hdr.current.clone().unwrap();
    let replacement = std::fs::read(files[1].path()).unwrap();
    std::fs::write(files[0].path(), replacement).unwrap();
    panel.press("Sample current frame");
    panel.settle();
    assert_eq!(panel.app.focused().revision.0, original.key.revision);
    let scopes = &panel.app.color_scopes;
    if let Some(current) = &scopes.hdr.current {
        assert_ne!(current.evidence.statistics, original.evidence.statistics);
    } else {
        assert!(matches!(scopes.error, Some(WorkerError::Media(_))));
    }
}

#[test]
fn leaving_hdr_clears_the_histogram_and_reference_before_an_sdr_sample() {
    let mut panel = Panel::new(solids());
    panel.seek(0, 1);
    sample(&mut panel);
    panel.press("Histogram");
    panel.press("Capture reference shot");
    assert!(panel.app.color_scopes.has_reference());
    panel.app.send_operation(Operation::SetColorContext {
        color_context: ColorContext::default(),
    });
    panel.settle();
    let text = crate::theme::painted_text(&panel.draw(vec![])).join(" ");
    assert!(
        text.contains("Vectorscope") && !text.contains("Histogram"),
        "{text}"
    );
    assert_eq!(panel.app.color_scopes.kind, ScopeKind::Waveform);
    assert!(!panel.app.color_scopes.has_reference());
    assert!(!panel.app.color_scopes.has_sample());
    assert_eq!(panel.app.color_scopes.spawned_workers, 1);
    panel.sample();
    assert!(panel.app.color_scopes.hdr.current.is_none());
}

mod renewal;
