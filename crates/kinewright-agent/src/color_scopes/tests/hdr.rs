use super::*;
use kinewright_core::{SolidColor, hdr_scopes};
use kinewright_media::{FfmpegMediaEngine, test_support::TempDirectory};

fn hdr_document() -> Document {
    let mut document = two_shot_document();
    document.color_context = ColorContext::hdr_rec2020();
    document
}

fn scopes(
    document: &Document,
    analysis: &dyn Analysis,
    mut args: Value,
) -> Result<Value, ScopeError> {
    args["stage"] = json!("post_grade_scene_float");
    video_scopes_v2(
        &Arc::new(document.clone()),
        TimelineRevision(7),
        analysis,
        &serde_json::from_value(args).unwrap(),
    )
}

#[test]
fn real_working_white_survives_preview_changes() {
    let mut document = hdr_document();
    document.resolution = (64, 36);
    document.media_pool.clear();
    for clip in &mut document.tracks[0].clips {
        clip.asset = AssetId::default();
        clip.content = ClipContent::Solid(SolidColor {
            r: 255,
            g: 255,
            b: 255,
        });
    }
    document.validate().unwrap();
    let root = TempDirectory::new("agent-hdr-scopes");
    let engine = FfmpegMediaEngine::new_with_paced_test_audio(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        root.path("data"),
    )
    .unwrap()
    .into_legacy_fixture();
    let measure = |document: &Document| {
        let result = scopes(document, &engine, json!({"include_grids":false})).unwrap();
        assert_eq!(result["stage"], "post_grade_scene_float");
        assert_eq!(result["units"], "nits");
        assert_eq!(result["timeline_revision"], 7);
        assert_eq!(
            result["resolution"]["renderer"],
            "analysis.working_proof_for_document"
        );
        serde_json::from_value::<hdr_scopes::Evidence>(result["core_evidence"].clone()).unwrap()
    };
    let first = measure(&document);
    assert!((first.statistics.luma.mean_nits - 203.0).abs() < 0.5);
    assert_eq!(first.histograms.bins, 257);
    assert!(first.grids.is_none());
    let monitor = |doc: &Document| {
        engine
            .monitor_proof_for_document(Arc::new(doc.clone()), TimeCode::ZERO)
            .unwrap()
            .image
    };
    let before = monitor(&document);
    document.color_context.management.preview.target_peak_nits = Some(500);
    assert_ne!(monitor(&document), before);
    assert_eq!(measure(&document), first);
    let mut graded = document.clone();
    graded.tracks[0].clips[0]
        .effects
        .push(kinewright_core::Effect {
            enabled: true,
            enabled_curve: None,
            id: kinewright_core::EffectId(1),
            name: "primary_correction".into(),
            parameters: BTreeMap::from([(
                "exposure_milli_stops".into(),
                kinewright_core::ParamValue::Integer(1000),
            )]),
            keyframes: BTreeMap::new(),
        });
    graded.validate().unwrap();
    let above_white = measure(&graded);
    assert!((above_white.statistics.luma.mean_nits - 466.37).abs() < 0.5);
    assert!(
        (hdr_scopes::compare(&first, &above_white)
            .unwrap()
            .luma_mean_nits
            - 263.37)
            .abs()
            < 0.5
    );
    document
        .color_context
        .management
        .working_reference
        .reference_white_nits = 160;
    document
        .color_context
        .management
        .working_reference
        .peak_nits = 4000;
    let changed = measure(&document);
    assert!((changed.statistics.luma.mean_nits - 160.0).abs() < 0.5);
    assert_eq!(changed.metadata.working_reference.peak_nits, 4000);
    assert_eq!(
        hdr_scopes::compare(&first, &changed).unwrap_err().code(),
        "scope_incomparable"
    );
}

#[test]
fn match_rejects_monitor_corrections_for_hdr() {
    let document = Arc::new(hdr_document());
    let analysis = StubAnalysis {
        frames: BTreeMap::from([(TimeCode(0), image())]),
        ..Default::default()
    };
    let args = serde_json::from_value(
        json!({"expected_revision":7,"reference_clip_id":1,"candidate_clip_ids":[2]}),
    )
    .unwrap();
    assert_eq!(
        plan_shot_match(&document, TimelineRevision(7), &analysis, &args)
            .unwrap_err()
            .code(),
        "scope_incomparable"
    );
    assert!(editor_plan(&document, &analysis).is_err());
    for index in 0..2 {
        let mut adapted = two_shot_document();
        adapted.media_pool[index].color_description =
            kinewright_core::ColorDescription::youtube_hlg();
        let adapted = Arc::new(adapted);
        let error = plan_shot_match(&adapted, TimelineRevision(7), &analysis, &args).unwrap_err();
        assert_eq!(error.code(), "scope_incomparable");
        assert_eq!(error.details()["field"], "source_profile");
        assert!(editor_plan(&adapted, &analysis).is_err());
    }
}

#[test]
fn match_rejects_hdr_footage_on_a_model_screen() {
    use kinewright_core::{CompositeId, Operation, Track, TrackId, TrackKind};
    let mut document = two_shot_document();
    let mut footage = document.media_pool[0].clone();
    footage.id = AssetId(3);
    footage.color_description = kinewright_core::ColorDescription::youtube_hlg();
    document.media_pool.push(footage);
    let model = crate::shots::tests::model_with_a_screen();
    document.model_assets.push(model.clone());
    let track = |id| Operation::AddTrack {
        track: Track {
            id: TrackId(id),
            kind: TrackKind::Video,
            name: None,
            sync_lock: false,
            clips: vec![],
        },
    };
    let clip = document.next_clip_id().unwrap();
    let shot = CompositeId(1);
    kinewright_core::apply_batch(
        &mut document,
        &[
            track(90),
            Operation::AddModelClip {
                model_asset: model.id,
                track: TrackId(90),
                timeline_start: TimeCode(0),
                duration: TimeCode(30),
                effects: vec![],
            },
            Operation::AddComposite {
                composite: shot,
                name: "footage".into(),
            },
            track(91).inside(shot),
            Operation::AddClip {
                track: TrackId(91),
                asset: AssetId(3),
                at: TimeCode(0),
                source: TimeCode(0)..TimeCode(30),
            }
            .inside(shot),
            Operation::SetModelScreen {
                clip,
                screen: Some(crate::shots::tests::screen(shot)),
            },
        ],
    )
    .unwrap();
    let analysis = StubAnalysis {
        frames: BTreeMap::from([(TimeCode(0), image())]),
        ..Default::default()
    };
    let args = serde_json::from_value(
        json!({"expected_revision":7,"reference_clip_id":1,"candidate_clip_ids":[2]}),
    )
    .unwrap();
    let error =
        plan_shot_match(&Arc::new(document), TimelineRevision(7), &analysis, &args).unwrap_err();
    assert_eq!(error.code(), "scope_incomparable");
    assert_eq!(error.details()["asset_id"], 3);
}

fn working(light: f32) -> kinewright_core::WorkingProof {
    kinewright_core::WorkingProof {
        image: kinewright_core::LinearRgbaImage {
            width: 2,
            height: 1,
            pixels: [light, light, light, 1.0].repeat(2),
        },
        metadata: kinewright_core::WorkingProofMetadata {
            render: MonitorProofMetadata::test_double(),
            stage: kinewright_core::WORKING_PROOF_STAGE.into(),
            encoding: kinewright_core::HDR_WORKING_PROOF_ENCODING.into(),
            raster_aspect_millionths: 2_000_000,
        },
    }
}

#[test]
fn float_samples_keep_frame_order_and_signed_light() {
    let mut peak = working(3.776_475);
    peak.image.pixels[0] = -1.0;
    let analysis = StubAnalysis {
        working: BTreeMap::from([(TimeCode(0), Ok(working(1.0))), (TimeCode(2), Ok(peak))]),
        ..Default::default()
    };
    let document = hdr_document();
    let list = scopes(
        &document,
        &analysis,
        json!({"frames":[2,0],"bins":257,"columns":2}),
    )
    .unwrap();
    let range = scopes(
        &document,
        &analysis,
        json!({"range":{"start":0,"end":4},"step_frames":2,"columns":2}),
    )
    .unwrap();
    assert_eq!(list["temporal"]["frames"], json!([2, 0]));
    assert_eq!(range["temporal"]["frames"], json!([0, 2]));
    assert_eq!(range["temporal"]["requested_range"]["half_open"], true);
    assert_eq!(list["sample_results"][0]["project_frame"], 2);
    assert_eq!(list["sample_results"][1]["metadata"]["units"], "nits");
    assert_eq!(list["core_evidence"], range["core_evidence"]);
    let e: hdr_scopes::Evidence = serde_json::from_value(list["core_evidence"].clone()).unwrap();
    assert_eq!(e.metadata.visible_pixel_count, 4);
    assert_eq!(e.statistics.red.negative_count, 1);
    assert!((e.statistics.luma.max_nits - 1000.0).abs() < 0.5);
    assert_eq!(e.grids.as_ref().unwrap().waveform.columns, 2);
    let mut broken = e.clone();
    broken.histograms.red.clear();
    assert_eq!(
        hdr_scopes::compare(&e, &broken).unwrap_err().code(),
        "scope_incomparable"
    );
}

#[test]
fn matte_coverage_replaces_alpha_and_intersects_the_roi() {
    let mut document = matte_scope_document();
    document.color_context = ColorContext::hdr_rec2020();
    let mut proof = working(1.0);
    proof.image.width = 4;
    proof.image.height = 2;
    proof.image.pixels = [1.0, 1.0, 1.0, 0.0].repeat(8);
    let mut analysis = StubAnalysis {
        working: BTreeMap::from([(TimeCode(0), Ok(proof))]),
        coverage: Some(raster_4x2(|x, _| {
            if x < 2 {
                [1, 1, 1, 255]
            } else {
                [0, 0, 0, 255]
            }
        })),
        ..Default::default()
    };
    let args = json!({"matte_region":{"clip_id":1,"effect_id":1},"roi":{"x":0.25,"y":0.0,"width":0.5,"height":1.0},"include_grids":false});
    let value = scopes(&document, &analysis, args.clone()).unwrap();
    let meta = &value["core_evidence"]["metadata"];
    assert_eq!(meta["visible_pixel_count"], 2);
    assert_eq!(meta["transparent_pixel_count"], 2);
    assert_eq!(meta["matte_region"]["covered_pixel_count"], 4);
    assert_eq!(meta["matte_region"]["clip"], 1);
    assert_eq!(meta["matte_region"]["effect"], 1);
    assert_eq!(value["matte_region"], meta["matte_region"]);
    assert_eq!(
        value["sample_results"][0]["matte_region"],
        meta["matte_region"]
    );
    analysis.coverage = Some(image());
    let error = scopes(&document, &analysis, args.clone()).unwrap_err();
    assert_eq!(error.details()["field"], "matte_region.raster");
    analysis.coverage = None;
    let error = scopes(&document, &analysis, args).unwrap_err();
    assert_eq!(error.code(), MATTE_REGION_UNAVAILABLE);
    assert_eq!(error.details()["observed"]["effect_id"], 1);
}

#[test]
fn invalid_requests_never_render() {
    let mut document = hdr_document();
    document.duration = TimeCode(130);
    let analysis = StubAnalysis::default();
    for (args, code) in [
        (json!({"bins":256}), "invalid_scope_request"),
        (json!({"bins":258}), "invalid_scope_request"),
        (
            json!({"resolution":"proxy"}),
            "unsupported_sampling_resolution",
        ),
        (
            json!({"proxy_sampling":true}),
            "unsupported_sampling_resolution",
        ),
        (json!({"columns":257}), "invalid_request"),
        (json!({"expected_revision":9}), "stale_revision"),
        (json!({"frames":[1,1]}), "invalid_temporal_range"),
        (
            json!({"range":{"start":0,"end":65},"step_frames":1}),
            "excessive_sample_request",
        ),
        (
            json!({"frames":(0..65).collect::<Vec<_>>()}),
            "excessive_sample_request",
        ),
    ] {
        assert_eq!(
            scopes(&document, &analysis, args.clone())
                .unwrap_err()
                .code(),
            code,
            "{args}"
        );
    }
    let err = scopes(&two_shot_document(), &analysis, json!({})).unwrap_err();
    assert_eq!(err.details()["field"], "working_space");
    let cancel = kinewright_core::AgentCancel::default();
    cancel.cancel();
    let error = cancel
        .scope(|| scopes(&document, &analysis, json!({})))
        .unwrap_err();
    assert_eq!(error.code(), "cancelled");
}

#[test]
fn invalid_second_proof_never_returns_a_partial_result() {
    let document = hdr_document();
    let check = |proof| {
        let analysis = StubAnalysis {
            working: BTreeMap::from([(TimeCode(0), Ok(working(1.0))), (TimeCode(1), proof)]),
            ..Default::default()
        };
        scopes(
            &document,
            &analysis,
            json!({"frames":[0,1],"include_grids":false}),
        )
        .unwrap_err()
    };
    let mut proxy = working(1.0);
    proxy.metadata.render.full_resolution = false;
    assert_eq!(check(Ok(proxy)).details()["field"], "full_resolution");
    let mut wrong = working(1.0);
    wrong.image.width = 4;
    wrong.image.height = 2;
    wrong.image.pixels = [1.0; 4].repeat(8);
    assert_eq!(check(Ok(wrong)).details()["field"], "source_resolution");
    let mut sdr = working(1.0);
    sdr.metadata.encoding = kinewright_core::WORKING_PROOF_ENCODING.into();
    assert_eq!(check(Ok(sdr)).details()["field"], "encoding");
    let mut mislabeled = working(1.0);
    mislabeled.metadata.stage = "monitoring_post_composite".into();
    assert_eq!(check(Ok(mislabeled)).details()["field"], "stage");
    assert_eq!(
        check(Ok(working(f32::NAN))).code(),
        "non_finite_scope_sample"
    );
    assert_eq!(check(Err(MediaError::Cancelled)).code(), "cancelled");
}

#[test]
fn selection_and_limits_apply_only_to_the_requested_stage() {
    let mut document = hdr_document();
    document.duration = TimeCode(128);
    let analysis = StubAnalysis {
        frames: BTreeMap::from([(TimeCode(0), image())]),
        working: (0..128)
            .step_by(2)
            .map(|at| (TimeCode(at), Ok(working(1.0))))
            .collect(),
        ..Default::default()
    };
    let value = scopes(
        &document,
        &analysis,
        json!({"range":{"start":0,"end":128},"include_grids":false}),
    )
    .unwrap();
    assert_eq!(value["temporal"]["step_frames"], 2);
    assert_eq!(value["temporal"]["sample_count"], 64);
    assert_eq!(value["temporal"]["sampled_frames"]["last"], 126);
    let document = Arc::new(document);
    let monitor = |args| {
        video_scopes_v2(
            &document,
            TimelineRevision(7),
            &analysis,
            &serde_json::from_value(args).unwrap(),
        )
    };
    let default = monitor(json!({"include_grids":false})).unwrap();
    assert_eq!(default["stage"], "monitoring_post_composite");
    assert!(default.get("units").is_none());
    assert_eq!(
        monitor(json!({"bins":257})).unwrap_err().code(),
        "invalid_request"
    );
    assert_eq!(
        monitor(json!({"stage":" POST_GRADE_SCENE_FLOAT "}))
            .unwrap_err()
            .code(),
        "unsupported_stage"
    );
    let args = serde_json::from_value(
        json!({"expected_revision":7,"clip_id":1,"stage":"post_grade_scene_float"}),
    )
    .unwrap();
    assert_eq!(
        analyze_color_shot(&document, TimelineRevision(7), &analysis, &args)
            .unwrap_err()
            .code(),
        "unsupported_stage"
    );
}

#[test]
fn typed_render_refusal_keeps_the_failing_field_and_frame() {
    let analysis = StubAnalysis {
        working: BTreeMap::from([(
            TimeCode(5),
            Err(MediaError::ColorContextInvalid {
                field: "peak_nits",
                observed: "0".into(),
                allowed: "400..=10000",
                location: None,
                reason: kinewright_core::ColorFailureKind::Settings,
            }),
        )]),
        ..Default::default()
    };
    let error = scopes(&hdr_document(), &analysis, json!({"frame":5})).unwrap_err();
    assert_eq!(error.code(), "color_context_invalid");
    assert_eq!(error.details()["field"], "peak_nits");
    assert_eq!(error.details()["observed"], "0");
    assert_eq!(error.details()["allowed"], "400..=10000");
    assert_eq!(error.details()["project_frame"], 5);
}

#[test]
fn registry_names_the_float_stage_and_its_units() {
    use crate::runtime::ToolSurfaceMetrics;
    let registry = crate::server::capability_registry_tools();
    let scopes = registry
        .iter()
        .find(|tool| tool.name == "get_video_scopes_v2")
        .unwrap();
    println!("registry={:?}", ToolSurfaceMetrics::measure(&registry));
    println!(
        "get_video_scopes_v2={:?}",
        ToolSurfaceMetrics::measure(std::slice::from_ref(scopes))
    );
    let stage = &scopes.input_schema["properties"]["stage"];
    assert_eq!(stage["default"], "monitoring_post_composite");
    assert!(
        stage["description"]
            .as_str()
            .unwrap()
            .contains(hdr_scopes::STAGE)
    );
    let description = scopes.description.as_deref().unwrap();
    assert!(description.contains("nits"));
    assert!(description.contains("257"));
}

#[test]
fn empty_frames_do_not_invent_black_or_hide_visible_frames() {
    let mut empty = working(0.0);
    empty.image.pixels.fill(0.0);
    let analysis = StubAnalysis {
        working: BTreeMap::from([(TimeCode(0), Ok(empty)), (TimeCode(1), Ok(working(1.0)))]),
        ..Default::default()
    };
    let document = hdr_document();
    let args = json!({"frames":[0,1],"include_grids":false});
    let result = scopes(&document, &analysis, args).unwrap();
    assert_eq!(
        result["sample_results"][0]["code"],
        "empty_scope_population"
    );
    assert_eq!(
        result["core_evidence"]["metadata"]["visible_pixel_count"],
        2
    );
    let mean = result["core_evidence"]["statistics"]["luma"]["mean_nits"]
        .as_f64()
        .unwrap();
    assert!((mean - 203.0).abs() < 0.5);
    assert_eq!(
        scopes(&document, &analysis, json!({"frame":0}))
            .unwrap_err()
            .code(),
        "empty_scope_population"
    );
}

#[test]
fn empty_hdr_roi_keeps_the_full_moving_matte_coverage() {
    let mut document = matte_scope_document();
    document.color_context = ColorContext::hdr_rec2020();
    let mut proof = working(1.0);
    proof.image.width = 4;
    proof.image.height = 2;
    proof.image.pixels = [1., 1., 1., 1.].repeat(8);
    let analysis = StubAnalysis {
        working: BTreeMap::from([(TimeCode(0), Ok(proof.clone())), (TimeCode(1), Ok(proof))]),
        coverage_by_frame: BTreeMap::from([
            (
                TimeCode(0),
                raster_4x2(|x, _| {
                    if x == 3 {
                        [1, 1, 1, 255]
                    } else {
                        [0, 0, 0, 255]
                    }
                }),
            ),
            (
                TimeCode(1),
                raster_4x2(|x, _| {
                    if x < 2 {
                        [1, 1, 1, 255]
                    } else {
                        [0, 0, 0, 255]
                    }
                }),
            ),
        ]),
        ..Default::default()
    };
    let value = scopes(
        &document,
        &analysis,
        json!({
            "frames":[0,1], "include_grids":false,
            "matte_region":{"clip_id":1,"effect_id":1},
            "roi":{"x":0.0,"y":0.0,"width":0.5,"height":1.0}
        }),
    )
    .unwrap();
    let samples = &value["sample_results"];
    assert_eq!(samples[0]["code"], "empty_scope_population");
    assert_eq!(samples[0].get("statistics"), Some(&Value::Null));
    assert_eq!(samples[1]["metadata"]["visible_pixel_count"], 4);
    for (frame, covered) in [(0, 2), (1, 4)] {
        let sample = &samples[frame];
        assert_eq!(sample["matte_region"]["clip"], 1);
        assert_eq!(sample["matte_region"]["effect"], 1);
        assert_eq!(sample["matte_region"]["covered_pixel_count"], covered);
        assert_eq!(sample["covered_pixel_count"], covered);
        assert_eq!(
            sample["matte_threshold"],
            kinewright_core::MATTE_SCOPE_THRESHOLD
        );
    }
}

#[test]
fn match_checks_the_rendered_layers_of_both_shots() {
    let analysis = StubAnalysis {
        frames: BTreeMap::from([(TimeCode(0), image())]),
        ..Default::default()
    };
    let args = serde_json::from_value(
        json!({"expected_revision":7,"reference_clip_id":1,"candidate_clip_ids":[2]}),
    )
    .unwrap();
    for index in [0, 1] {
        let mut doc = two_shot_document();
        let mut overlay = doc.tracks[0].clone();
        overlay.id = kinewright_core::TrackId(2);
        overlay.clips = vec![overlay.clips[index].clone()];
        overlay.clips[0].id = ClipId(3);
        overlay.clips[0].asset = AssetId(3);
        let mut hdr = doc.media_pool[0].clone();
        hdr.id = AssetId(3);
        hdr.path = "overlay.mp4".into();
        hdr.color_description = kinewright_core::ColorDescription::youtube_hlg();
        doc.media_pool.push(hdr);
        doc.tracks.push(overlay);
        let mut doc = Arc::new(doc);
        let result = plan_shot_match(&doc, TimelineRevision(7), &analysis, &args);
        let error = result.expect_err("HDR plate entered an SDR shot match");
        assert_eq!(error.code(), "scope_incomparable");
        assert_eq!(error.details()["asset_id"], 3);
        assert_eq!(error.details()["clip_id"], 3);
        assert!(
            editor_plan(&doc, &analysis)
                .unwrap_err()
                .contains("SDR footage")
        );
        Arc::make_mut(&mut doc).tracks[1].clips[0].enabled = false;
        plan_shot_match(&doc, TimelineRevision(7), &analysis, &args).unwrap();
        editor_plan(&doc, &analysis).unwrap();
    }
}
