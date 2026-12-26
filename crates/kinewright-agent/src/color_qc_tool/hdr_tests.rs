use super::*;
use kinewright_core::{
    ColorContext, Command, Effect, Event, ParamValue, Query, QueryResult, RefusedMedia,
};
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{GeneratedMedia, TempDirectory, single_clip_document},
};
use kinewright_project::operation_actor::Core;
use rmcp::{
    RoleClient, ServiceExt as _, model::CallToolRequestParams,
    transport::StreamableHttpClientTransport,
};

fn inspect(doc: &Arc<Document>, analysis: &dyn Analysis, args: Value) -> Result<Value, ScopeError> {
    get_color_qc(
        doc,
        TimelineRevision(7),
        analysis,
        &serde_json::from_value(args).unwrap(),
    )
}

#[test]
fn delivery_rejections_precede_rendering_and_preserve_the_field() {
    let mut doc = Arc::new(Document {
        duration: TimeCode(2),
        ..Document::default()
    });
    for lane in ["preview_sdr", "sdr_from_hdr", "youtube_hlg"] {
        let err = inspect(&doc, &RefusedMedia, json!({"delivery_lane":lane})).unwrap_err();
        assert_eq!(err.code(), "color_qc_invalid_request");
        assert_eq!(err.details()["field"], "delivery_lane");
        assert_eq!(err.details()["observed"], lane);
    }
    Arc::make_mut(&mut doc).color_context = ColorContext::hdr_rec2020();
    for (args, field, code) in [
        (
            json!({"delivery_lane":"preview_sdr"}),
            "delivery_lane",
            "color_qc_invalid_request",
        ),
        (
            json!({"delivery_lane":"youtube_hlg","delivery_bit_depth":"eight"}),
            "delivery_bit_depth",
            "color_qc_invalid_request",
        ),
        (
            json!({"checks":["per_node"]}),
            "checks",
            "color_qc_hdr_per_node_unavailable",
        ),
        (
            json!({"checks":["skin"]}),
            "checks",
            COLOR_QC_REGION_REQUIRED,
        ),
        (
            json!({"max_nodes":17}),
            "max_nodes",
            "color_qc_node_budget_exceeded",
        ),
        (
            json!({"frame":0,"timecode":0}),
            "timecode",
            COLOR_QC_FRAME_SELECTOR_CONFLICT,
        ),
        (json!({"frame":2}), "frame", COLOR_QC_FRAME_OUT_OF_RANGE),
    ] {
        let err = inspect(&doc, &RefusedMedia, args).unwrap_err();
        assert_eq!(err.code(), code);
        let details = err.details();
        assert_eq!(details["field"], field);
        for key in ["observed", "allowed", "recovery_action"] {
            assert!(!details[key].is_null(), "{details}");
        }
    }
    let stale = inspect(
        &doc,
        &RefusedMedia,
        json!({"expected_revision":6,"delivery_lane":"preview_sdr"}),
    )
    .unwrap_err();
    assert_eq!(stale.code(), "stale_revision");
}

fn white_clip() -> GeneratedMedia {
    GeneratedMedia::ffmpeg(
        "hdr-qc-white",
        &[
            "-f",
            "lavfi",
            "-i",
            "color=white:size=64x36:rate=24",
            "-frames:v",
            "6",
            "-c:v",
            "libx264",
            "-vf",
            "setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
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
    )
}

fn engine(root: &TempDirectory) -> kinewright_media::SessionMedia {
    FfmpegMediaEngine::new_with_paced_test_audio(
        FfmpegMediaEngine::test_gpu_context().unwrap(),
        root.path("data"),
    )
    .unwrap()
    .into_legacy_fixture()
}

fn close(value: &Value, nits: f64) {
    assert!(
        (value.as_f64().unwrap() - nits).abs() < 0.5,
        "{value} vs {nits} nits"
    );
}

async fn call(client: &rmcp::Peer<RoleClient>, args: Value) -> Value {
    let result = client
        .call_tool(
            CallToolRequestParams::new("invoke_capability").with_arguments(
                json!({"name":"get_color_qc","arguments":args})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(false), "{result:?}");
    result.structured_content.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_measures_delivery_white_without_publishing_programme_or_decoded_evidence() {
    let root = TempDirectory::new("hdr-qc-mcp");
    let media = Arc::new(engine(&root));
    let clip = white_clip();
    let mut doc = single_clip_document(media.probe(clip.path()).unwrap());
    doc.color_context = ColorContext::hdr_rec2020();
    doc.color_context.management.preview.target_peak_nits = Some(500);
    let core = Core::for_test(doc.clone()).unwrap();
    let server = crate::McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let body = call(&client, json!({"clip_id":1})).await;
    assert_eq!(body["evidence_only"], true);
    assert_eq!(body["applied"], false);
    assert_eq!(body["full_resolution"], true);
    assert_eq!(body["stage"], WORKING_PROOF_STAGE);
    let sdr = &body["report"];
    eprintln!("SDR from HDR at frame 3: {}", sdr["light_estimate"]);
    assert_eq!(sdr["project_frame"], 3);
    assert_eq!(sdr["target"]["lane"], "sdr_from_hdr");
    assert_eq!(sdr["target"]["target_peak_nits"], 100);
    assert_eq!(sdr["delivery_bit_depth"], 8);
    assert_eq!(sdr["matrix"], "bt709");
    assert!(
        sdr["working_gamut"]["definition"]
            .as_str()
            .unwrap()
            .contains("Rec.2020")
    );
    assert!(
        sdr["output_gamut"]["definition"]
            .as_str()
            .unwrap()
            .contains("Rec.709")
    );
    close(&sdr["light_estimate"]["max_rgb_nits"], 88.243_641);
    let ten = call(
        &client,
        json!({"delivery_lane":"sdr_from_hdr","delivery_bit_depth":"ten","checks":[]}),
    )
    .await;
    assert_eq!(ten["report"]["predicted_ycbcr"]["bit_depth"], 10);
    assert_eq!(ten["report"].get("tags"), Some(&Value::Null));
    assert_eq!(ten["report"]["light_estimate"], sdr["light_estimate"]);
    let hlg = call(
        &client,
        json!({
            "frame": 3,
            "delivery_lane": "youtube_hlg",
            "expected_revision": body["timeline_revision"],
        }),
    )
    .await;
    assert_eq!(hlg["timeline_revision"], body["timeline_revision"]);
    assert_hlg_report(&hlg);
    let Event::QueryResult(QueryResult::Document(after)) =
        core.request(Command::Query(Query::Document)).unwrap()
    else {
        panic!("missing snapshot")
    };
    assert_eq!(*after, doc);
    client.cancel().await.unwrap();
}

fn assert_hlg_report(hlg: &Value) {
    let report = &hlg["report"];
    assert_eq!(report["raster"], json!([64, 36]));
    assert_eq!(report["target"]["lane"], "youtube_hlg");
    assert_eq!(report["target"]["target_peak_nits"], 1000);
    assert_eq!(report["delivery_bit_depth"], 10);
    assert_eq!(report["matrix"], "bt2020_ncl");
    assert!(
        report["output_gamut"]["definition"]
            .as_str()
            .unwrap()
            .contains("Rec.2020")
    );
    assert_eq!(report["tags"]["tag_source"], "materialised_export_settings");
    assert_eq!(report["tags"]["expected"]["transfer"], "arib_std_b67");
    let signal = &report["predicted_ycbcr"];
    eprintln!("HLG at frame 3: {} {signal}", report["light_estimate"]);
    assert_eq!(signal["source"], "predicted");
    assert_eq!(signal["bit_depth"], 10);
    assert!(
        (72_069..=72_109).contains(&signal["luma"]["minimum_code_hundredths"].as_i64().unwrap())
    );
    for field in [
        "eetf_clipped_pixels",
        "gamut_compressed_pixels",
        "y_clamped_pixels",
    ] {
        assert_eq!(report[field], 0);
    }
    let light = &report["light_estimate"];
    assert_eq!(light["pixel_count"], 64 * 36);
    assert_eq!(light["stage"], "rendered_display_before_signal_encoding");
    for field in ["max_rgb_nits", "mean_max_rgb_nits", "mean_luminance_nits"] {
        close(&light[field], 203.);
    }
    let encoded = hlg.to_string();
    for key in [
        "programme_light",
        "max_cll_nits",
        "max_fall_nits",
        "decoded_native_planes",
        "technical_pass",
    ] {
        assert!(!encoded.contains(key));
    }
}

#[test]
fn graded_matte_intersects_the_roi_and_skin_is_withheld() {
    let root = TempDirectory::new("hdr-qc-grade");
    let media = engine(&root);
    let clip = white_clip();
    let doc = Arc::new(single_clip_document(media.probe(clip.path()).unwrap()));
    let before = inspect(&doc, &media, json!({})).unwrap();
    assert_eq!(before["report"]["delivery_bit_depth"], 8);
    assert_eq!(before["assumptions"].as_array().unwrap().len(), 6);
    assert!(before["report"].get("light_estimate").is_none());
    assert!(before["report"].get("input_transforms").is_none());
    let mut graded = (*doc).clone();
    graded.color_context = ColorContext::hdr_rec2020();
    graded.tracks[0].clips[0].effects.push(Effect {
        id: EffectId(7),
        enabled: true,
        enabled_curve: None,
        name: "primary_correction".into(),
        parameters: [
            ("exposure_milli_stops", 1000),
            ("matte_enabled", 1),
            ("matte_window_count", 1),
            ("matte_window0_shape_token", 1),
            ("matte_window0_center_x_basis_points", 5000),
            ("matte_window0_center_y_basis_points", 5000),
            ("matte_window0_half_width_basis_points", 2500),
            ("matte_window0_half_height_basis_points", 2500),
            ("matte_window0_feather_basis_points", 0),
        ]
        .into_iter()
        .map(|(key, v)| (key.to_owned(), ParamValue::Integer(v)))
        .collect(),
        keyframes: std::collections::BTreeMap::new(),
    });
    let mut graded = Arc::new(graded);
    let args = json!({"timecode":2,"delivery_lane":"youtube_hlg","checks":["skin"],
        "roi":NormalizedRoi::new(0,0,5000,10000),"matte_region":{"clip_id":1,"effect_id":7}});
    let body = inspect(&graded, &media, args.clone()).unwrap();
    let report = &body["report"];
    assert_eq!(
        report["region"]["matte_region"]["covered_pixel_count"],
        32 * 18
    );
    assert_eq!(report["region"]["region_pixel_count"], 16 * 18);
    assert_eq!(report["light_estimate"]["pixel_count"], 16 * 18);
    close(&report["light_estimate"]["mean_max_rgb_nits"], 466.37);
    assert_eq!(report["skin_withheld_reason"], "skin_sdr_only");
    assert!(report.get("skin").is_none());
    eprintln!("HLG graded region: {}", report["light_estimate"]);
    Arc::make_mut(&mut graded).tracks[0].clips[0].effects[0]
        .parameters
        .insert("exposure_milli_stops".into(), ParamValue::Integer(2000));
    let clipped = inspect(&graded, &media, json!({"frame":2})).unwrap();
    assert_eq!(clipped["report"]["eetf_clipped_pixels"], 32 * 18);
    assert_eq!(
        clipped["report"]["predicted_ycbcr"]["luma"]["maximum_code_hundredths"],
        23500
    );
    let mut disjoint = args;
    disjoint["roi"] = json!(NormalizedRoi::new(0, 0, 2500, 10000));
    assert_eq!(
        inspect(&graded, &media, disjoint).unwrap_err().code(),
        "color_qc_region_empty"
    );
    assert_eq!(inspect(&doc, &media, json!({})).unwrap(), before);
}

#[test]
fn hdr_domains_follow_the_full_render_when_frame_measurement_uses_a_crop() {
    let root = TempDirectory::new("cc8-qc-rendered-domains");
    let media = engine(&root);
    let file = white_clip();
    let mut doc = single_clip_document(media.probe(file.path()).unwrap());
    doc.color_context = ColorContext::hdr_rec2020();
    let clip = &mut doc.tracks[0].clips[0];
    clip.effects.push(Effect {
        id: EffectId(7),
        name: "primary_correction".into(),
        enabled: true,
        enabled_curve: None,
        parameters: [("exposure_milli_stops".to_owned(), ParamValue::Integer(1000))]
            .into_iter()
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
    });
    let mut doc = Arc::new(doc);
    let args = json!({"frame":2,"delivery_lane":"youtube_hlg",
        "roi": NormalizedRoi::new(0,0,5000,5000)});
    let exposed = inspect(&doc, &media, args.clone()).unwrap();
    let report = &exposed["report"];
    assert_eq!(report["light_estimate"]["pixel_count"], 32 * 18);
    close(&report["light_estimate"]["mean_max_rgb_nits"], 466.37);
    assert_eq!(
        report["node_domains"],
        json!([{
            "clip":1,"effect":7,"project_frame":2,"stage":"primary_tonal",
            "evaluated_pixels":64 * 36,"below_pixels":0,"above_pixels":64 * 36,
            "outside_pixels":64 * 36
        }])
    );
    Arc::make_mut(&mut doc).tracks[0].clips[0].effects[0].enabled = false;
    let bypass = inspect(&doc, &media, args).unwrap();
    assert_eq!(bypass["report"]["node_domains"], json!([]));
    close(
        &bypass["report"]["light_estimate"]["mean_max_rgb_nits"],
        203.,
    );
}

#[test]
fn hdr_qc_only_publishes_programme_light_from_a_matching_completed_export() {
    use kinewright_core::{ColorDescription, DeliveryProfile, Export, ExportCancellation};
    let root = TempDirectory::new("cc8-qc-programme");
    let media = engine(&root);
    let file = white_clip();
    let mut doc = single_clip_document(media.probe(file.path()).unwrap());
    doc.color_context = ColorContext::hdr_rec2020();
    let mut doc = Arc::new(doc);
    let request = json!({"timecode":3,"delivery_lane":"youtube_hlg",
        "roi":NormalizedRoi::new(0,0,5000,5000)});
    let before = inspect(&doc, &media, request.clone()).unwrap();
    assert!(before["report"].get("programme_light").is_none());
    let mut job = DeliveryProfile::SourceMaster.export_settings(
        &doc,
        DeliveryEncodeDepth::Ten,
        ExportCancellation::default(),
    );
    job.delivery_color = ColorDescription::youtube_hlg();
    let (tx, _rx) = crossbeam_channel::unbounded();
    let light = media
        .export_document_reporting(Arc::clone(&doc), &root.path("reference.mp4"), job, tx)
        .unwrap()
        .programme_light
        .unwrap();
    assert!(light.complete);
    assert_eq!(light.frames_measured, 6);
    let after = inspect(&doc, &media, request.clone()).unwrap();
    assert_eq!(after["report"]["light_estimate"]["pixel_count"], 32 * 18);
    let measured = &after["report"]["programme_light"];
    assert_eq!(measured, &json!(light));
    assert_eq!(measured["active_area"]["width"], 64);
    close(&measured["max_cll_nits"], 203.);
    let sdr = inspect(
        &doc,
        &media,
        json!({"timecode":3,"delivery_bit_depth":"ten"}),
    )
    .unwrap();
    assert!(sdr["report"].get("programme_light").is_none());
    Arc::make_mut(&mut doc)
        .color_context
        .management
        .working_reference
        .peak_nits = 2000;
    let changed = inspect(&doc, &media, request).unwrap();
    assert!(changed["report"].get("programme_light").is_none());
}

#[test]
fn missing_footage_elsewhere_does_not_erase_a_valid_hdr_frame_measurement() {
    use kinewright_core::{AssetId, ColorDescription, DeliveryProfile, Export, ExportCancellation};

    let root = TempDirectory::new("cc8-qc-unavailable");
    let media = engine(&root);
    let file = white_clip();
    let later = root.path("second.mp4");
    std::fs::copy(file.path(), &later).unwrap();
    let mut doc = single_clip_document(media.probe(file.path()).unwrap());
    doc.color_context = ColorContext::hdr_rec2020();
    let mut second = media.probe(&later).unwrap();
    second.id = AssetId(2);
    let mut clip = doc.tracks[0].clips[0].clone();
    clip.id = ClipId(2);
    clip.timeline_start = doc.duration;
    clip.asset = second.id;
    doc.tracks[0].clips.push(clip);
    doc.media_pool.push(second);
    doc.duration = TimeCode(12);
    doc.validate().unwrap();
    let doc = Arc::new(doc);
    let mut settings = DeliveryProfile::SourceMaster.export_settings(
        &doc,
        DeliveryEncodeDepth::Ten,
        ExportCancellation::default(),
    );
    settings.delivery_color = ColorDescription::youtube_hlg();
    let (tx, _rx) = crossbeam_channel::unbounded();
    let movie = root.path("reference.mp4");
    media
        .export_document_reporting(Arc::clone(&doc), &movie, settings.clone(), tx)
        .unwrap();
    let args = json!({"frame":1,"delivery_lane":"youtube_hlg"});
    let prior = inspect(&doc, &media, args.clone()).unwrap();
    assert_eq!(prior["report"]["programme_light"]["frames_measured"], 12);
    std::fs::remove_file(&later).unwrap();
    assert!(!matches!(
        media.programme_light_for_document(Arc::clone(&doc), &settings),
        Ok(Some(_))
    ));
    let surviving = inspect(&doc, &media, args).unwrap();
    assert!(surviving["report"].get("programme_light").is_none());
    assert_eq!(
        surviving["report"]["light_estimate"],
        prior["report"]["light_estimate"]
    );
    assert!(
        inspect(
            &doc,
            &media,
            json!({"frame":8,"delivery_lane":"youtube_hlg"})
        )
        .is_err()
    );
}

#[test]
fn pq_input_clipping_survives_sdr_qc_with_and_without_node_attribution() {
    let root = TempDirectory::new("pq-to-sdr-qc");
    let media = engine(&root);
    let clip = GeneratedMedia::pq_highlight();
    let asset = media.probe(clip.path()).unwrap();
    let id = asset.id;
    let mut document = single_clip_document(asset);
    document.resolution = (32, 18);
    let doc = Arc::new(document);
    for checks in [json!(["range"]), json!(["range", "per_node"])] {
        let result = inspect(
            &doc,
            &media,
            json!({
                "timecode": 2, "checks": checks,
                "roi": NormalizedRoi::new(0, 0, 5000, 10000)
            }),
        )
        .unwrap();
        let report = &result["report"];
        assert_eq!(report["visible_pixel_count"], 16 * 18);
        assert_eq!(
            report["input_transforms"],
            json!([{
                "asset": id, "source_frame": 2,
                "decoded_pixels": 64*36, "clipped_channels": 3*64*36,
                "compressed_pixels": 0, "below_black_channels": 0, "clamped_luma_pixels": 0
            }])
        );
        assert!(report.get("input_transforms_truncated").is_none());
        assert!(report.get("light_estimate").is_none());
        assert_eq!(
            report["nodes"].is_object(),
            checks.as_array().unwrap().len() == 2
        );
    }
}

#[test]
fn pq_input_clipping_identifies_a_partial_source_list_after_attribution() {
    let root = TempDirectory::new("pq-many-frames");
    let media = engine(&root);
    let clip = GeneratedMedia::pq_highlight();
    let document =
        kinewright_media::test_support::pq_highlight_stack(media.probe(clip.path()).unwrap());
    let result = inspect(
        &Arc::new(document),
        &media,
        json!({"timecode": 2, "checks": ["range", "per_node"]}),
    )
    .unwrap();
    let report = &result["report"];
    let rows = report["input_transforms"].as_array().unwrap();
    assert_eq!(rows.len(), 64);
    assert_eq!(report["input_transforms_truncated"], true);
    for (frame, row) in rows.iter().enumerate() {
        assert_eq!(row["source_frame"], frame);
        assert_eq!(row["clipped_channels"], 6912);
    }
    assert!(
        result["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item
                .as_str()
                .unwrap()
                .contains("Additional HDR source frames were omitted"))
    );
}
