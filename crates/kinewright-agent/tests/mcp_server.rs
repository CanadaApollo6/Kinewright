use std::{path::PathBuf, sync::Arc, time::Duration};

use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64};
use kinewright_agent::McpServer;
use kinewright_core::{
    Analysis, AssetId, Clip, ClipId, Command, Document, Effect, EffectId, Event, Marker, MarkerId,
    MediaAsset, MediaError, MediaEvent, MediaKind, ParamValue, Playback, Query, QueryResult,
    Rational, TimeCode, Track, TrackId, TrackKind,
};
use kinewright_media::{
    FfmpegMediaEngine,
    test_support::{GeneratedMedia, single_clip_document},
};
use kinewright_project::operation_actor::Core;
use rmcp::{
    RoleClient, ServiceExt as _,
    model::{CallToolRequest, CallToolRequestParams, CallToolResult, ClientRequest},
    service::{PeerRequestOptions, RunningService},
    transport::StreamableHttpClientTransport,
};
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn compact_runtime_applies_a_plan_and_rejects_direct_internal_tools() {
    let core = Core::for_test(Document::default()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let tools = client.list_tools(None).await.unwrap().tools;
    assert_eq!(tools.len(), 7);
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        kinewright_agent::compact_tool_names()
    );

    let direct = client
        .call_tool(
            CallToolRequestParams::new("add_track").with_arguments(
                json!({"expected_revision": 0, "track": {"id": 7, "kind": "Video", "clips": []}})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(direct.is_error, Some(true));
    assert!(
        direct.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("internal capability")
    );
    assert!(query_document(&core).tracks.is_empty());

    let prepared = prepare_plan(
        &client,
        0,
        json!([
            {"op": "add_track", "track": {"id": 7, "kind": "Video", "clips": []}},
            {"op": "set_track_sync_lock", "track": 7, "locked": false},
            {"op": "add_marker", "marker": {
                "id": 1,
                "position": 0,
                "label": "Review",
                "color_token": 0
            }}
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false));
    let result = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(false));
    let outcome = &result.content[0].as_text().unwrap().text;
    assert!(outcome.contains("op 1 add_track: applied"));
    assert!(outcome.contains("tracks 0->1"));
    let Event::QueryResult(QueryResult::Document(document)) =
        core.request(Command::Query(Query::Document)).unwrap()
    else {
        panic!("expected document query result");
    };
    assert_eq!(document.tracks[0].id, TrackId(7));
    assert!(!query_document(&core).tracks[0].sync_lock);

    let timeline_state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    assert_eq!(timeline_state.is_error, Some(false));
    assert!(
        timeline_state.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("track 7 video sync_lock=false clips=0")
    );

    assert_eq!(query_document(&core).markers[0].id, MarkerId(1));

    let rejected = prepare_plan(
        &client,
        1,
        json!([{"op": "add_track", "track": {"id": 7, "kind": "Video", "clips": []}}]),
    )
    .await;
    assert_eq!(rejected.is_error, Some(true));
    assert!(
        rejected.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("track 7 occurs more than once")
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn cc8_proof_follows_the_locked_input_and_labels_the_preview() {
    use kinewright_core::{
        ColorContext, ColorPrimaries, ColorTransfer, ColorWhitePoint, Insertion, IntentId,
        SourceInterpretation, VersionedIntent,
    };
    let file = proof_hlg_source();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(file.path()).unwrap();
    assert_eq!(asset.color_description.transfer, ColorTransfer::AribStdB67);
    let mut doc = single_clip_document(asset);
    doc.color_context = ColorContext::hdr_rec2020();
    doc.color_context.management.preview.target_peak_nits = Some(120);
    let mut hashes = Vec::new();
    let mut measurements = Vec::new();
    for (locked, clipped) in [(false, false), (true, false), (false, false), (false, true)] {
        if clipped {
            let hard_clip = VersionedIntent::new(IntentId::HardClipInspect);
            doc.color_context.management.preview.tone_intent = hard_clip;
            doc.color_context.management.preview.gamut_intent = hard_clip;
        }
        if locked {
            doc.color_context.management.sources.insert(
                doc.media_pool[0].id,
                SourceInterpretation::Explicit {
                    transfer: ColorTransfer::Smpte2084,
                    primaries: ColorPrimaries::Bt2020,
                    white: ColorWhitePoint::D65,
                    ref_white_nits: 203,
                    ref_peak_nits: 2000,
                    gamma_rule_version: 1,
                    insertion: Insertion::default(),
                    input_intent: VersionedIntent::new(IntentId::DisplayToScene),
                },
            );
        } else {
            doc.color_context.management.sources.clear();
        }
        doc.validate().unwrap();
        let server = McpServer::start(
            Core::for_test(doc.clone()).unwrap(),
            media.clone(),
            media.clone(),
        )
        .unwrap();
        let client =
            ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
                .await
                .unwrap();
        let proof = invoke_capability(
            &client,
            "render_color_proof",
            json!({
                "expected_revision":0,"timecode":3,"clip_id":1,
                "parameters":{"exposure_milli_stops":1000}
            }),
        )
        .await;
        let manifest = proof.structured_content.as_ref().unwrap();
        assert_eq!(proof.is_error, Some(false), "{manifest}");
        let title = &proof.content[0].as_text().unwrap().text;
        let expected = if clipped {
            "SDR preview · 120 nits · Hard clip · Clip gamut"
        } else {
            "SDR preview · 120 nits · EETF · Compress gamut"
        };
        assert!(title.contains(expected), "{title}");
        let fingerprint = hdr_proof_hashes(manifest, locked);
        hashes.push(
            ["before_rgba8_pixels_sha256", "after_rgba8_pixels_sha256"]
                .map(|name| fingerprint[name].as_str().unwrap().to_owned()),
        );
        let qc = invoke_capability(
            &client,
            "get_color_qc",
            json!({"timecode":3,"delivery_lane":"youtube_hlg"}),
        )
        .await;
        assert_eq!(qc.is_error, Some(false), "{qc:?}");
        let light = qc.structured_content.unwrap()["report"]["light_estimate"].clone();
        assert_eq!(light["pixel_count"], 128 * 72);
        measurements.push(light);
        client.cancel().await.unwrap();
        server.shutdown();
    }
    for (position, image) in ["before", "after"].iter().enumerate() {
        assert_ne!(hashes[0][position], hashes[1][position], "lock {image}");
        assert_eq!(hashes[0][position], hashes[2][position], "restored {image}");
        assert_ne!(hashes[0][position], hashes[3][position], "preview {image}");
    }
    assert_ne!(measurements[0], measurements[1]);
    assert_eq!(measurements[0], measurements[2]);
    assert_eq!(measurements[0], measurements[3]);
}

fn proof_hlg_source() -> GeneratedMedia {
    GeneratedMedia::ffmpeg(
        "proof-hlg",
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=128x72:rate=24",
            "-frames:v",
            "8",
            "-c:v",
            "libx264",
            "-pix_fmt",
            "yuv420p10le",
            "-profile:v",
            "high10",
            "-vf",
            "setparams=range=limited:color_primaries=bt2020:color_trc=arib-std-b67:colorspace=bt2020nc",
            "-x264-params",
            "colorprim=bt2020:transfer=arib-std-b67:colormatrix=bt2020nc",
            "-color_primaries",
            "bt2020",
            "-color_trc",
            "arib-std-b67",
            "-colorspace",
            "bt2020nc",
            "-color_range",
            "tv",
        ],
        "mp4",
    )
}

fn hdr_proof_hashes(manifest: &serde_json::Value, locked: bool) -> &serde_json::Value {
    let profile = if locked { "pq_rec2020" } else { "hlg_rec2020" };
    assert_eq!(manifest["source_profile"], profile);
    assert_eq!(
        manifest["ordered_stage_names"][3],
        "primaries_white_point_to_working_bt2020"
    );
    assert_eq!(
        manifest["source"]["raw_description"]["transfer"],
        "arib_std_b67"
    );
    assert_eq!(manifest["source"]["interpretation"]["locked"], locked);
    assert_eq!(
        manifest["source"]["interpretation"]["reference_mismatch"],
        locked
    );
    assert_eq!(
        manifest["active_rendered_layers"][0]["source"]["status"]["supported_profile"],
        profile
    );
    assert_eq!(
        manifest["active_rendered_sources"][0]["source"]["interpretation"],
        manifest["source"]["interpretation"]
    );
    assert_eq!(
        manifest["color_context"]["working_reference"]["space"],
        "hdr2020"
    );
    assert_eq!(manifest["color_context"]["preview"]["lane"], "preview_sdr");
    assert_eq!(
        manifest["color_context"]["preview"]["target_peak_nits"],
        120
    );
    assert_eq!(manifest["decoded_delivery"], false);
    assert_eq!(manifest["formats"]["output"]["raster"], json!([128, 72]));
    let fingerprint = &manifest["hashes"];
    assert_ne!(
        fingerprint["before_rgba8_pixels_sha256"],
        fingerprint["after_rgba8_pixels_sha256"]
    );
    assert_eq!(
        manifest["active_rendered_layers"][0]["source"]["interpretation"],
        manifest["source"]["interpretation"]
    );
    fingerprint
}

#[tokio::test(flavor = "multi_thread")]
async fn cc8_invalid_colour_plan_returns_typed_recovery_over_mcp() {
    let original = Document {
        color_context: kinewright_core::ColorContext::hdr_rec2020(),
        ..Document::default()
    };
    let core = Core::for_test(original.clone()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let mut invalid = original.color_context.clone();
    invalid.management.working_reference.peak_nits = 399;
    let invalid = json!(invalid);
    assert!(serde_json::from_value::<kinewright_core::ColorContext>(invalid.clone()).is_err());
    let mut saved = json!(original);
    saved["color_context"] = invalid.clone();
    assert!(serde_json::from_value::<Document>(saved).is_err());
    let tagged = json!({"SetColorContext":{"color_context":invalid}});
    assert!(serde_json::from_value::<Operation>(tagged.clone()).is_err());
    let mut malformed = tagged.clone();
    malformed["SetColorContext"]["color_context"]["extra"] = json!(true);
    let malformed = prepare_plan(&client, 0, json!([malformed])).await;
    assert_eq!(malformed.is_error, Some(true));
    assert!(
        malformed.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("unknown field")
    );
    let rejected = prepare_plan(
        &client,
        0,
        json!([{"op":"set_color_context", "color_context": invalid}]),
    )
    .await;
    assert_eq!(rejected.is_error, Some(true));
    let body = rejected
        .structured_content
        .as_ref()
        .unwrap_or_else(|| panic!("{rejected:?}"));
    assert_eq!(body["code"], "color_context_invalid");
    assert_eq!(body["field"], "peak_nits");
    assert_eq!(body["observed"], "399");
    assert_eq!(body["allowed"], "400..=10000");
    assert_eq!(body["op_number"], 1);
    assert!(body.get("plan_id").is_none());
    let tagged = json!([tagged]);
    let stale = prepare_plan(&client, 1, tagged.clone()).await;
    assert!(
        stale.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("revision conflict")
    );
    let tagged = prepare_plan(&client, 0, tagged).await;
    assert_eq!(tagged.structured_content.as_ref(), Some(body));
    assert_eq!(query_document(&core), original);

    let reset = &body["recoveries"][0]["kind"]["operation"];
    let prepared = prepare_plan(&client, 0, json!([reset])).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));
    assert_eq!(
        query_document(&core).color_context,
        kinewright_core::ColorContext::sdr_rec709()
    );
    client.cancel().await.unwrap();
    server.shutdown();
}

fn cc8_qualifier(domain: i64) -> Operation {
    Operation::AddEffect {
        clip: ClipId(1),
        effect: Effect {
            id: EffectId(3),
            name: "primary_correction".into(),
            enabled: true,
            enabled_curve: None,
            parameters: [
                ("matte_enabled", 1),
                ("matte_qualifier_enabled", 1),
                ("matte_domain_token", domain),
            ]
            .map(|(name, value)| (name.to_owned(), ParamValue::Integer(value)))
            .into(),
            keyframes: std::collections::BTreeMap::default(),
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn cc8_refused_skin_add_does_not_target_a_rolled_back_effect() {
    let mut original = edit_plan_document();
    original.color_context = kinewright_core::ColorContext::hdr_rec2020();
    let core = Core::for_test(original.clone()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let rejected = prepare_plan(&client, 0, json!([cc8_qualifier(1)])).await;
    assert_eq!(rejected.is_error, Some(true));
    let body = rejected
        .structured_content
        .as_ref()
        .unwrap_or_else(|| panic!("{rejected:?}"));
    assert_eq!(body["code"], "color_node_domain_unsupported");
    assert_eq!(body["clip"], 1);
    assert_eq!(body["effect"], 3);
    assert_eq!(query_document(&core), original);
    assert_eq!(body["recoveries"].as_array().unwrap().len(), 1, "{body}");
    assert!(body["recoveries"][0]["kind"]["explain"].is_string());

    let corrected = cc8_qualifier(0);
    mo3_commit(&client, 0, json!([corrected])).await;
    corrected.apply(&mut original).unwrap();
    assert_eq!(query_document(&core), original);
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn cc8_disable_targets_the_shot_that_owns_the_qualifier() {
    let mut original = edit_plan_document();
    cc8_qualifier(1).apply(&mut original).unwrap();
    for id in [7, 8] {
        Operation::MakeComposite {
            composite: kinewright_core::CompositeId(id),
            name: format!("Shot {id}"),
            clips: vec![original.tracks[0].clips[0].id],
        }
        .apply(&mut original)
        .unwrap();
    }
    let core = Core::for_test(original.clone()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let hdr = Operation::SetColorContext {
        color_context: kinewright_core::ColorContext::hdr_rec2020(),
    };
    let rejected = prepare_plan(&client, 0, json!([hdr])).await;
    assert_eq!(rejected.is_error, Some(true));
    let body = rejected
        .structured_content
        .as_ref()
        .unwrap_or_else(|| panic!("{rejected:?}"));
    assert_eq!(body["code"], "color_node_domain_unsupported");
    assert_eq!(query_document(&core), original);
    let disable = &body["recoveries"][0]["kind"]["operation"];
    mo3_commit(&client, 0, json!([disable, hdr])).await;
    let recovered = query_document(&core);
    assert_eq!(
        recovered.color_context,
        kinewright_core::ColorContext::hdr_rec2020()
    );
    assert_eq!(
        recovered
            .every_clip()
            .find(|c| c.id == ClipId(1))
            .unwrap()
            .effects[0]
            .static_integer_parameter("matte_qualifier_enabled"),
        Some(0)
    );
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), original);
    core.request(Command::Redo).unwrap();
    assert_eq!(query_document(&core), recovered);
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn edit_plans_cross_the_real_mcp_server_atomically_with_one_confirmation() {
    let original = edit_plan_document();
    let core = Core::for_test(original.clone()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let confirmations = server.confirmations();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let prepared = prepare_plan(
        &client,
        0,
        json!([
            {"op": "add_track", "track": {"id": 2, "kind": "Video", "clips": []}},
            {"op": "move_clip", "clip": 1, "to_track": 2, "to": 0}
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false));
    let applied = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(applied.is_error, Some(false));
    let applied_text = &applied.content[0].as_text().unwrap().text;
    assert!(applied_text.contains("op 1 add_track: applied"));
    assert!(applied_text.contains("op 2 move_clip: applied"));
    assert!(
        applied_text.contains("cuttable silence"),
        "plan result must include the silence completion footer: {applied_text}"
    );
    let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
        panic!("one undo should restore the pre-plan document");
    };
    assert_eq!(&*doc, &original);

    let rejected = prepare_plan(
        &client,
        2,
        json!([
            {"op": "add_track", "track": {"id": 2, "kind": "Video", "clips": []}},
            {"op": "add_track", "track": {"id": 2, "kind": "Video", "clips": []}}
        ]),
    )
    .await;
    assert_eq!(rejected.is_error, Some(true));
    let rejected_text = &rejected.content[0].as_text().unwrap().text;
    assert!(rejected_text.contains("edit plan is invalid"));
    assert_eq!(query_document(&core), original);

    let destructive = prepare_plan(&client, 2, json!([{"op": "remove_track", "track": 1}])).await;
    assert_eq!(destructive.is_error, Some(false));
    let (approved, ()) = tokio::join!(
        client.call_tool(commit_request(2, &destructive)),
        resolve_plan_confirmation(confirmations.clone(), true),
    );
    let approved = approved.unwrap();
    assert_eq!(approved.is_error, Some(false));
    assert!(query_document(&core).tracks.is_empty());
    let Event::DocumentChanged { doc, .. } = core.request(Command::Undo).unwrap() else {
        panic!("undo should restore the approved destructive plan");
    };
    assert_eq!(&*doc, &original);

    let destructive = prepare_plan(&client, 4, json!([{"op": "remove_track", "track": 1}])).await;
    assert_eq!(destructive.is_error, Some(false));
    let (refused, ()) = tokio::join!(
        client.call_tool(commit_request(4, &destructive)),
        resolve_plan_confirmation(confirmations, false),
    );
    let refused = refused.unwrap();
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(query_document(&core), original);

    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn ripple_marker_position_renders_through_the_real_mcp_server() {
    let mut document = edit_plan_document();
    document.markers.push(Marker {
        id: MarkerId(1),
        position: TimeCode(30),
        label: "Review cut".to_owned(),
        color_token: 0,
    });
    let core = Core::for_test(document).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let prepared = prepare_plan(
        &client,
        0,
        json!([{"op": "ripple_insert_gap", "track": 1, "at": 30, "duration": 15}]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false));
    let ripple = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(ripple.is_error, Some(false));
    assert_eq!(
        query_document(&core).marker(MarkerId(1)).unwrap().position,
        TimeCode(45)
    );

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    assert_eq!(state.is_error, Some(false));
    assert!(
        state.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("marker 1 at=45f/1.500s color=0 label=\"Review cut\"")
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// PF1 review B F2: a client's `notifications/cancelled` reaches a frame
/// proof waiting in the agent lane, through the production path (MCP
/// `call_tool` -> `spawn_blocking` -> `frame_at` -> `thumbnail_for_document`).
/// Before the fix the job stayed queued and uncancelled until the lane freed.
#[tokio::test(flavor = "multi_thread")]
async fn a_cancelled_tool_call_cancels_its_waiting_frame_proof() {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30000/1001",
        "-frames:v",
        "30",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    let generated = GeneratedMedia::ffmpeg("pf1-cancel", &arguments, "mp4");
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core, media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let hold = media.hold_agent_lane();
    let request = ClientRequest::CallToolRequest(CallToolRequest::new(
        CallToolRequestParams::new("invoke_capability").with_arguments(
            json!({"name": "get_frame_at", "arguments": {"timecode": 1}})
                .as_object()
                .unwrap()
                .clone(),
        ),
    ));
    let handle = client
        .peer()
        .send_cancellable_request(request, PeerRequestOptions::no_options())
        .await
        .unwrap();
    let until = |wanted: (usize, usize)| {
        let deadline = std::time::Instant::now() + Duration::from_secs(20);
        while hold.waiting() != wanted {
            assert!(
                std::time::Instant::now() < deadline,
                "waiting {:?}, wanted {wanted:?}",
                hold.waiting()
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    until((1, 0));
    handle.cancel(Some("test".to_owned())).await.unwrap();
    until((1, 1));
    drop(hold);

    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn visual_proof_and_analysis_lifecycle_work_on_generated_media() {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30000/1001",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-frames:v",
        "60",
        "-t",
        "2.002",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    arguments.extend(["-c:a", "aac", "-shortest"]);
    let generated = GeneratedMedia::ffmpeg("m3", &arguments, "mp4");
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let mut document = single_clip_document(asset);
    document.tracks[0].clips[0].effects.push(Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(1),
        name: "opacity".to_owned(),
        parameters: std::collections::BTreeMap::from([(
            "percent".to_owned(),
            ParamValue::Integer(0),
        )]),
        keyframes: std::collections::BTreeMap::new(),
    });
    document.tracks[0].clips[0].effects.push(Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(2),
        name: "mask".to_owned(),
        parameters: std::collections::BTreeMap::from([
            ("center_x_percent".to_owned(), ParamValue::Integer(50)),
            ("center_y_percent".to_owned(), ParamValue::Integer(50)),
            ("width_percent".to_owned(), ParamValue::Integer(40)),
            ("height_percent".to_owned(), ParamValue::Integer(40)),
        ]),
        keyframes: std::collections::BTreeMap::new(),
    });
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let result = invoke_capability(&client, "get_frame_at", json!({"timecode": 30})).await;

    assert_eq!(result.is_error, Some(false));
    let image = result
        .content
        .iter()
        .find_map(|content| content.as_image())
        .expect("tool result must contain image content");
    assert_eq!(image.mime_type, "image/png");
    let png = BASE64.decode(&image.data).unwrap();
    assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
    let decoded = image::load_from_memory(&png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (320, 180));
    assert!(decoded.width() <= 512);
    assert!(
        decoded
            .to_rgba8()
            .pixels()
            .all(|pixel| pixel.0 == [0, 0, 0, 255]),
        "proof frames must use the compositor and include timeline effects"
    );

    let storyboard = invoke_capability(
        &client,
        "get_timeline_storyboard",
        json!({"frame_count": 4, "max_width": 160}),
    )
    .await;
    assert_eq!(storyboard.is_error, Some(false));
    let manifest = storyboard
        .structured_content
        .as_ref()
        .expect("storyboard must publish a machine-readable manifest");
    assert_eq!(manifest["timeline_revision"], 0);
    assert_eq!(manifest["cells"][0]["project_frame"], 0);
    assert_eq!(manifest["cells"][3]["project_frame"], 59);
    let storyboard_image = storyboard
        .content
        .iter()
        .find_map(|content| content.as_image())
        .expect("storyboard must contain image content");
    let png = BASE64.decode(&storyboard_image.data).unwrap();
    let decoded = image::load_from_memory(&png).unwrap();
    assert_eq!((decoded.width(), decoded.height()), (652, 90));

    let tracking = invoke_capability(
        &client,
        "track_mask_region",
        json!({
            "clip_id": 1,
            "effect_id": 2,
            "start_local_frame": 0,
            "end_local_frame": 11,
            "step_frames": 5,
            "max_width": 64
        }),
    )
    .await;
    assert_eq!(tracking.is_error, Some(false));
    let tracking = tracking
        .structured_content
        .as_ref()
        .expect("tracking must return machine-readable keyframe operations");
    assert_eq!(tracking["timeline_revision"], 0);
    assert_eq!(tracking["observations"].as_array().unwrap().len(), 3);
    assert_eq!(
        tracking["prepared_edit_plan"]["preview"]["operation_count"],
        2
    );
    assert_eq!(tracking["coordinate_space"]["thumbnail"]["width"], 64);
    assert_eq!(tracking["coordinate_space"]["thumbnail"]["height"], 36);
    assert_eq!(tracking["coordinate_space"]["samples"][0]["scale"], 1.0);
    assert_eq!(tracking["coordinate_space"]["samples"][0]["offset_x"], 0.0);
    assert_eq!(tracking["coordinate_space"]["box_percent"], json!([40, 40]));
    assert_eq!(
        tracking["curves"]["center_x_percent"]["keyframes"][0]["value"],
        51
    );
    assert_eq!(
        tracking["curves"]["center_y_percent"]["keyframes"][0]["value"],
        51
    );
    assert_eq!(tracking["observations"][0]["layer_center_x_percent"], 51);
    assert_eq!(tracking["observations"][0]["center_x_percent"], 51);
    assert_eq!(
        tracking["observations"][0]["composite_center_x_percent"],
        51
    );

    let requested = invoke_capability(
        &client,
        "request_analysis",
        json!({"asset_id": 1, "kinds": ["beat"]}),
    )
    .await;
    assert_eq!(requested.is_error, Some(false));
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        let status =
            invoke_capability(&client, "get_analysis_status", json!({"asset_id": 1})).await;
        let jobs = status.structured_content.as_ref().unwrap()["jobs"]
            .as_array()
            .unwrap();
        let beat = jobs
            .iter()
            .find(|job| job["kind"] == "beat")
            .expect("uniform lifecycle must include beat analysis");
        if beat["phase"] == "ready" {
            break;
        }
        assert_ne!(beat["phase"], "failed", "beat job failed: {beat}");
        assert!(
            tokio::time::Instant::now() < deadline,
            "beat analysis did not finish: {beat}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let beats = invoke_capability(&client, "get_timeline_beats", json!({"min_strength": 0})).await;
    assert_eq!(beats.is_error, Some(false));
    assert!(beats.structured_content.as_ref().unwrap()["beats"].is_array());

    client.cancel().await.unwrap();
    server.shutdown();
}

/// The encoder settings and complete BT.709 source-colour tagging every
/// managed fixture in this file shares.
///
/// The colour tools classify a source from exactly these fields, so the
/// fixtures have to agree on them exactly; only the inputs and the container
/// tail differ between them.
const MANAGED_BT709_ENCODE_ARGUMENTS: [&str; 16] = [
    "-c:v",
    "libx264",
    "-vf",
    "setparams=range=limited:color_primaries=bt709:color_trc=bt709:colorspace=bt709",
    "-pix_fmt",
    "yuv420p",
    "-g",
    "60",
    "-color_primaries",
    "bt709",
    "-color_trc",
    "bt709",
    "-colorspace",
    "bt709",
    "-color_range",
    "tv",
];

/// Generate one managed BT.709 fixture clip for the colour tools.
fn managed_color_media() -> GeneratedMedia {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30",
        "-frames:v",
        "60",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    GeneratedMedia::ffmpeg("cc-color", &arguments, "mp4")
}

/// Split the single fixture clip into two shots so `plan_shot_match` has one
/// explicit reference and one explicit candidate.
fn two_shot_color_document(asset: &MediaAsset) -> Document {
    let mut document = single_clip_document(asset.clone());
    let half = TimeCode(asset.duration.0 / 2);
    document.tracks[0].clips[0].source_range = TimeCode::ZERO..half;
    let mut second = document.tracks[0].clips[0].clone();
    second.id = ClipId(2);
    second.source_range = half..asset.duration;
    second.timeline_start = half;
    document.tracks[0].clips.push(second);
    document
}

#[tokio::test(flavor = "multi_thread")]
async fn cc1_color_context_plan_and_commit_advance_the_revision_exactly_once() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    assert_eq!(context.is_error, Some(false));
    let context = context
        .structured_content
        .as_ref()
        .expect("get_color_context must publish machine-readable status");
    let revision = context["timeline_revision"].as_u64().unwrap();
    assert_eq!(revision, 0);
    // CC1 §5: video-only layers, ordered chain, source raster, sampling marker.
    assert_eq!(context["sampling_region"], json!(null));
    assert_eq!(context["layer_scope"], "video_tracks_only");
    assert_eq!(context["clips"][0]["z_order"], 0);
    assert!(context["clips"][0]["effects"].is_array());
    assert_eq!(
        context["assets"][0]["source"]["formats"]["input"]["raster"],
        json!([320, 180])
    );
    assert_eq!(
        context["assets"][0]["source"]["status"]["status"],
        "supported"
    );

    let plan = invoke_capability(
        &client,
        "plan_primary_correction",
        json!({
            "expected_revision": revision,
            "clip_id": 1,
            "parameters": {"exposure_milli_stops": 500}
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false));
    let plan = plan
        .structured_content
        .as_ref()
        .expect("plan_primary_correction must publish exact operations")
        .clone();
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["no_change"], false);
    assert_eq!(plan["created_new_node"], true);
    assert_eq!(plan["existing_primary_node_count"], 0);
    let target_effect_id = plan["target_effect_id"].as_u64().unwrap();
    assert_eq!(query_document(&core).tracks[0].clips[0].effects.len(), 0);

    let prepared = prepare_plan(&client, revision, plan["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    let committed = client
        .call_tool(commit_request(revision, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));

    let after = query_document(&core);
    let effects = &after.tracks[0].clips[0].effects;
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].name, "primary_correction");
    assert_eq!(effects[0].id.0, target_effect_id);
    assert_eq!(
        effects[0].parameters["exposure_milli_stops"],
        ParamValue::Integer(500)
    );

    let after_context = invoke_capability(&client, "get_color_context", json!({})).await;
    assert_eq!(
        after_context.structured_content.as_ref().unwrap()["timeline_revision"]
            .as_u64()
            .unwrap(),
        revision + 1,
        "one committed plan must advance the revision exactly once"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// MO1 §10 gate 9: `plan_motion` proposes a push-in over the live transport,
/// inside the 4 KiB budget, and the caller commits the exact operations
/// through the ordinary prepare/commit path; the plan itself applies nothing.
#[tokio::test(flavor = "multi_thread")]
async fn mo1_plan_motion_push_in_applies() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let duration = asset.duration.0;
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let plan = invoke_capability(
        &client,
        "plan_motion",
        json!({
            "expected_revision": 0,
            "clip_id": 1,
            "preset": "push_in",
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{plan:?}");
    let text = plan.content[0].as_text().unwrap().text.clone();
    let plan = plan
        .structured_content
        .as_ref()
        .expect("plan_motion must publish exact operations")
        .clone();
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["evidence_only"], true);
    assert_eq!(plan["preset"], "push_in");
    let bytes = text.len() + plan.to_string().len();
    assert!(
        bytes < 4_096,
        "the served push_in renders {bytes} B against a 4 KiB budget"
    );
    assert_eq!(query_document(&core).tracks[0].clips[0].effects.len(), 0);

    let prepared = prepare_plan(&client, 0, plan["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let after = query_document(&core);
    let effects = &after.tracks[0].clips[0].effects;
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].name, "transform");
    let curve = effects[0].keyframes.get("scale_fine_hundredths").unwrap();
    assert_eq!(curve.keyframes.len(), 2);
    assert_eq!(
        (curve.keyframes[0].at.0, curve.keyframes[0].value),
        (0, 10_000)
    );
    assert_eq!(
        (curve.keyframes[1].at.0, curve.keyframes[1].value),
        (duration - 1, 12_000)
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn plan_motion_custom_easing_survives_prepare_and_commit() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let plan = invoke_capability(
        &client,
        "plan_motion",
        json!({
            "expected_revision":0,"clip_id":1,"range":[4,21],"preset":"pulse","strength_percent":50
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{plan:?}");
    let mut ops = plan.structured_content.unwrap()["operations"].take();
    let keys = &mut ops[1]["SetEffectKeyframes"]["curve"]["keyframes"];
    assert_eq!(keys[0]["at"], 4);
    assert_eq!(keys[1]["value"], 10_500);
    assert_eq!(keys[2]["at"], 20);
    keys[0]["interpolation"] = json!({"bezier":{"x1":0,"y1":0,"x2":0,"y2":255}});
    let prepared = prepare_plan(&client, 0, ops).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert!(query_document(&core).tracks[0].clips[0].effects.is_empty());
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    let after = query_document(&core);
    let curve = &after.tracks[0].clips[0].effects[0].keyframes["scale_fine_hundredths"];
    assert_eq!(curve.value_at(TimeCode(5)), Some(10_250));
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn agent_trim_preserves_a_saved_moves_timing_through_prepare_and_commit() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut doc = single_clip_document(media.probe(generated.path()).unwrap());
    let curve: kinewright_core::AutomationCurve = serde_json::from_value(json!({
        "motion":{"frames":60, "positions":[0,5,30,54,59], "protected":{"intro":5,"outro":5}},
        "keyframes":[
            {"at":0,"value":0,"interpolation":"linear"},
            {"at":5,"value":100,"interpolation":{"bezier":{"x1":45,"y1":200,"x2":170,"y2":255}}},
            {"at":30,"value":80,"interpolation":"ease_in_out"},
            {"at":54,"value":100,"interpolation":"linear"},
            {"at":59,"value":0,"interpolation":"linear"}
        ]
    }))
    .unwrap();
    let mut enabled = curve.clone();
    for key in &mut enabled.keyframes {
        key.value = i64::from(key.value > 0);
    }
    doc.tracks[0].clips[0].effects.push(Effect {
        enabled: true,
        enabled_curve: Some(enabled),
        id: EffectId(1),
        name: "opacity".into(),
        parameters: std::collections::BTreeMap::new(),
        keyframes: [("percent".into(), curve.clone())].into(),
    });
    let core = Core::for_test(doc.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let trim = |end| json!([{"TrimClip":{"clip":1,"new_source":{"start":10,"end":end}}}]);
    let too_short = prepare_plan(&client, 0, trim(19)).await;
    assert_eq!(too_short.is_error, Some(true), "{too_short:?}");
    let prepared = prepare_plan(&client, 0, trim(50)).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert_eq!(query_document(&core), doc);
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    let after = query_document(&core);
    let mut expected = curve;
    for (key, at) in expected.keyframes.iter_mut().zip([0, 5, 20, 34, 39]) {
        key.at = TimeCode(at);
    }
    assert_eq!(
        after.tracks[0].clips[0].effects[0].keyframes["percent"],
        expected
    );
    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let summary = &state.content[0].as_text().unwrap().text;
    assert_eq!(summary.matches("(auto-fit)").count(), 2, "{summary}");
    let info = invoke_capability(&client, "get_clip_info", json!({"clip_id":1})).await;
    let text = &info.content[0].as_text().unwrap().text;
    let enabled = after.tracks[0].clips[0].effects[0]
        .enabled_curve
        .as_ref()
        .unwrap();
    for (name, channel) in [("percent", &expected), ("enabled", enabled)] {
        let json = serde_json::to_string(channel).unwrap();
        assert!(text.contains(&format!("{name}={json}")), "{text}");
    }
    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC5 §7 / §9.2.15: `plan_secondary_correction` → `prepare_edit_plan` →
/// `commit_edit_plan` lands the exact `matte_*` parameters across the live
/// transport, and the plan itself applies nothing.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc5_secondary_plan_and_commit_land_the_matte_parameters() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let revision = context.structured_content.as_ref().unwrap()["timeline_revision"]
        .as_u64()
        .unwrap();
    assert_eq!(revision, 0);

    let plan = invoke_capability(
        &client,
        "plan_secondary_correction",
        json!({
            "expected_revision": revision,
            "clip_id": 1,
            "node_kind": "color_wheels",
            "windows": [{
                "shape": "ellipse",
                "center_x": 6_000,
                "center_y": 4_000,
                "half_width": 1_500,
                "half_height": 2_000,
                "feather": 1_200,
            }],
            "qualifier": {
                "saturation_low": 3_000,
                "saturation_high": 9_000,
            },
            "mix_basis_points": 7_500,
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false));
    let plan = plan
        .structured_content
        .as_ref()
        .expect("plan_secondary_correction must publish exact operations")
        .clone();
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["evidence_only"], true);
    assert_eq!(plan["kind"], "color_wheels");
    assert_eq!(plan["created_new_node"], true);
    assert_eq!(plan["insert_index"], 0);
    let target_effect_id = plan["target_effect_id"].as_u64().unwrap();
    // Every requested integer is echoed back under its generated name.
    assert_eq!(plan["requested_parameters"]["matte_enabled"], 1);
    assert_eq!(plan["requested_parameters"]["matte_window_count"], 1);
    assert_eq!(plan["requested_parameters"]["matte_window0_shape_token"], 2);
    assert_eq!(
        plan["requested_parameters"]["matte_window0_feather_basis_points"],
        1_200
    );
    assert_eq!(plan["requested_parameters"]["matte_qualifier_enabled"], 1);
    assert_eq!(
        plan["requested_parameters"]["matte_mix_basis_points"],
        7_500
    );
    // The proposal's own matte, in the CC5 §7 manifest shape.
    assert_eq!(plan["matte"]["enabled"], true);
    assert_eq!(plan["matte"]["window_count"], 1);
    assert_eq!(plan["matte"]["combine"], "union");
    assert_eq!(plan["matte"]["mix_basis_points"], 7_500);
    assert_eq!(plan["matte"]["windows"].as_array().unwrap().len(), 1);
    assert_eq!(plan["matte"]["windows"][0]["shape"], "ellipse");
    // Nothing is applied by the plan itself.
    assert_eq!(query_document(&core).tracks[0].clips[0].effects.len(), 0);

    // A stale revision fails closed before anything is prepared.
    let stale = invoke_capability(
        &client,
        "plan_secondary_correction",
        json!({
            "expected_revision": revision + 9,
            "clip_id": 1,
            "node_kind": "color_wheels",
            "windows": [{"center_x": 6_000}],
        }),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));

    // CC5 §2.1: a technical input transform cannot carry a matte.
    let technical = invoke_capability(
        &client,
        "plan_secondary_correction",
        json!({
            "expected_revision": revision,
            "clip_id": 1,
            "node_kind": "technical_lut",
            "windows": [{"center_x": 6_000}],
        }),
    )
    .await;
    assert_eq!(technical.is_error, Some(true));
    assert_eq!(
        technical.structured_content.as_ref().unwrap()["code"],
        "matte_unsupported_node_kind"
    );

    let prepared = prepare_plan(&client, revision, plan["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    let committed = client
        .call_tool(commit_request(revision, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));

    let after = query_document(&core);
    let effects = &after.tracks[0].clips[0].effects;
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].name, "color_wheels");
    assert_eq!(effects[0].id.0, target_effect_id);
    for (name, value) in [
        ("matte_enabled", 1),
        ("matte_window_count", 1),
        ("matte_mix_basis_points", 7_500),
        ("matte_qualifier_enabled", 1),
        ("matte_saturation_low_basis_points", 3_000),
        ("matte_saturation_high_basis_points", 9_000),
        ("matte_window0_shape_token", 2),
        ("matte_window0_center_x_basis_points", 6_000),
        ("matte_window0_center_y_basis_points", 4_000),
        ("matte_window0_half_width_basis_points", 1_500),
        ("matte_window0_half_height_basis_points", 2_000),
        ("matte_window0_feather_basis_points", 1_200),
    ] {
        assert_eq!(
            effects[0].parameters.get(name),
            Some(&ParamValue::Integer(value)),
            "committed node must carry {name} = {value}"
        );
    }
    // CC5 §2.2: an omitted control resolves to its neutral and is not stored.
    for name in [
        "matte_invert",
        "matte_combine_token",
        "matte_window0_invert",
        "matte_window0_rotation_centidegrees",
        "matte_window1_center_x_basis_points",
    ] {
        assert_eq!(
            effects[0].parameters.get(name),
            None,
            "a neutral control must not be stored"
        );
    }

    // The manifest now carries the CC5 §7 `matte` object.
    let after_context = invoke_capability(&client, "get_color_context", json!({})).await;
    let after_context = after_context.structured_content.as_ref().unwrap();
    assert_eq!(
        after_context["timeline_revision"].as_u64().unwrap(),
        revision + 1,
        "one committed plan must advance the revision exactly once"
    );
    let nodes = after_context["clips"][0]["color_nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    let matte = &nodes[0]["matte"];
    assert_eq!(matte["enabled"], true);
    assert_eq!(matte["active"], true);
    assert_eq!(matte["window_count"], 1);
    assert_eq!(matte["mix_basis_points"], 7_500);
    assert_eq!(matte["qualifier"]["enabled"], true);
    assert_eq!(matte["qualifier"]["saturation_low_basis_points"], 3_000);
    assert_eq!(matte["qualifier"]["saturation_high_basis_points"], 9_000);
    assert_eq!(matte["qualifier"]["hue_leg_disabled"], true);
    let windows = matte["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1);
    assert_eq!(windows[0]["shape"], "ellipse");
    assert_eq!(windows[0]["center_x_basis_points"], 6_000);
    assert_eq!(windows[0]["feather_basis_points"], 1_200);

    let wheels = invoke_capability(
        &client,
        "plan_color_wheels",
        json!({
            "expected_revision": revision + 1,
            "clip_id": 1,
            "parameters": {"gain_red_thousandths": 1_200},
        }),
    )
    .await;
    assert_eq!(wheels.is_error, Some(false));
    let wheels = wheels.structured_content.as_ref().unwrap().clone();
    assert_eq!(
        wheels["target_effect_id"].as_u64().unwrap(),
        target_effect_id,
        "the grade must land on the matted node, not on a second one"
    );
    let prepared = prepare_plan(&client, revision + 1, wheels["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    assert_eq!(
        client
            .call_tool(commit_request(revision + 1, &prepared))
            .await
            .unwrap()
            .is_error,
        Some(false)
    );

    let inspect = invoke_capability(
        &client,
        "inspect_grade_matte",
        json!({
            "expected_revision": revision + 2,
            "clip_id": 1,
            "effect_id": target_effect_id,
            "timecode": 0,
        }),
    )
    .await;
    let inspect_body = inspect.structured_content.as_ref().unwrap();
    if inspect.is_error == Some(true) {
        assert!(
            std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
                .ok()
                .as_deref()
                == Some("1"),
            "inspect_grade_matte refused: {inspect_body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 \
             to accept an unavailable matte proof on a machine with no usable adapter."
        );
        assert_eq!(inspect_body["code"], "matte_proof_unavailable");
        assert_eq!(inspect_body["applied"], false);
        assert_eq!(inspect_body["details"]["observed"]["has_matte"], true);
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a matte proof; \
             inspect_grade_matte's measured statistics were not exercised."
        );
    } else {
        assert_eq!(inspect_body["effect_id"], target_effect_id);
        assert_eq!(inspect_body["kind"], "color_wheels");
        assert_eq!(
            inspect_body["matte_threshold"],
            "coverage_greater_than_zero"
        );
        let total = inspect_body["statistics"]["total_pixel_count"]
            .as_u64()
            .unwrap();
        let covered = inspect_body["statistics"]["covered_pixel_count"]
            .as_u64()
            .unwrap();
        assert!(total > 0);
        assert!(covered > 0, "the matte covered nothing: {inspect_body}");
        assert!(
            covered < total,
            "the matte covered the whole frame: {inspect_body}"
        );
        assert_eq!(inspect_body["covered_pixel_count"], covered);
    }

    // Read-only either way: the committed revision did not move.
    assert_eq!(
        invoke_capability(&client, "get_color_context", json!({}))
            .await
            .structured_content
            .as_ref()
            .unwrap()["timeline_revision"]
            .as_u64()
            .unwrap(),
        revision + 2
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC3 §8/§10.3 fixture 11: `plan_color_wheels` is evidence-only over the real
/// transport, its exact operations survive prepare/commit, and the resulting
/// node is visible in the ordered `color_nodes` manifest afterwards.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc3_color_wheels_plan_and_commit_create_the_ordered_node() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    let revision = context["timeline_revision"].as_u64().unwrap();
    assert_eq!(revision, 0);
    assert_eq!(
        context["clips"][0]["color_nodes"].as_array().unwrap().len(),
        0
    );

    let plan = invoke_capability(
        &client,
        "plan_color_wheels",
        json!({
            "expected_revision": revision,
            "clip_id": 1,
            "parameters": {"gain_red_thousandths": 1_200, "lift_master_basis_points": -500}
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false));
    let plan = plan
        .structured_content
        .as_ref()
        .expect("plan_color_wheels must publish exact operations")
        .clone();
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["evidence_only"], true);
    assert_eq!(plan["no_change"], false);
    assert_eq!(plan["created_new_node"], true);
    assert_eq!(plan["existing_color_node_count"], 0);
    assert_eq!(plan["kind"], "color_wheels");
    let target_effect_id = plan["target_effect_id"].as_u64().unwrap();
    assert_eq!(query_document(&core).tracks[0].clips[0].effects.len(), 0);

    // A stale revision fails closed before anything is prepared.
    let stale = invoke_capability(
        &client,
        "plan_color_wheels",
        json!({
            "expected_revision": revision + 9,
            "clip_id": 1,
            "parameters": {"gain_red_thousandths": 1_200}
        }),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));

    let prepared = prepare_plan(&client, revision, plan["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    let committed = client
        .call_tool(commit_request(revision, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));

    let after = query_document(&core);
    let effects = &after.tracks[0].clips[0].effects;
    assert_eq!(effects.len(), 1);
    assert_eq!(effects[0].name, "color_wheels");
    assert_eq!(effects[0].id.0, target_effect_id);
    assert_eq!(
        effects[0].parameters["gain_red_thousandths"],
        ParamValue::Integer(1_200)
    );
    assert_eq!(
        effects[0].parameters["lift_master_basis_points"],
        ParamValue::Integer(-500)
    );

    let after_context = invoke_capability(&client, "get_color_context", json!({})).await;
    let after_context = after_context.structured_content.as_ref().unwrap();
    assert_eq!(
        after_context["timeline_revision"].as_u64().unwrap(),
        revision + 1,
        "one committed plan must advance the revision exactly once"
    );
    let nodes = after_context["clips"][0]["color_nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["stage_index"], 0);
    assert_eq!(nodes[0]["kind"], "color_wheels");
    assert_eq!(nodes[0]["effect_id"], target_effect_id);
    assert_eq!(nodes[0]["bypass"], 0);
    assert_eq!(nodes[0]["active"], true);
    assert_eq!(nodes[0]["inactive_reason"], json!(null));
    assert_eq!(nodes[0]["parameters"]["gain_red_thousandths"], 1_200);
    assert_eq!(nodes[0]["parameters"]["gamma_master_thousandths"], 1_000);

    // The same clip now takes a curves node in place beside the wheels node.
    let curves = invoke_capability(
        &client,
        "plan_color_curves",
        json!({
            "expected_revision": revision + 1,
            "clip_id": 1,
            "curves": {"master": [[0, 0], [5_000, 6_000], [10_000, 10_000]]}
        }),
    )
    .await;
    assert_eq!(curves.is_error, Some(false));
    let curves = curves.structured_content.as_ref().unwrap().clone();
    assert_eq!(curves["existing_color_node_count"], 1);
    assert_eq!(curves["created_new_node"], true);
    let prepared = prepare_plan(&client, revision + 1, curves["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    let committed = client
        .call_tool(commit_request(revision + 1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));

    let final_context = invoke_capability(&client, "get_color_context", json!({})).await;
    let final_context = final_context.structured_content.as_ref().unwrap();
    let nodes = final_context["clips"][0]["color_nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[1]["stage_index"], 1);
    assert_eq!(nodes[1]["kind"], "color_curves");
    assert_eq!(
        nodes[1]["curves"]["master"]["points"],
        json!([[0, 0], [5_000, 6_000], [10_000, 10_000]])
    );
    assert_eq!(nodes[1]["curves"]["master"]["truncated"], false);
    assert_eq!(nodes[1]["active"], true);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC4 §8, §10.3.14: the look planner is evidence-only over the live
/// transport, binds to the analyzed revision, and lands the ordered node
/// through the ordinary prepare/commit path.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc4_creative_look_plan_and_commit_create_the_ordered_node() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let warm = kinewright_media::BuiltinLook::Warm;
    let mut document = single_clip_document(asset);
    document.lut_assets = vec![warm.to_lut_asset(kinewright_core::LutAssetId(1))];
    document.tracks[0].clips[0].effects = vec![Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(1),
        name: "primary_correction".to_owned(),
        parameters: [("exposure_milli_stops".to_owned(), ParamValue::Integer(250))]
            .into_iter()
            .collect(),
        keyframes: std::collections::BTreeMap::default(),
    }];
    document.validate().expect("the seeded CC4 stack is valid");

    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    server.set_project_path(Some(std::env::temp_dir().join(format!(
        "kinewright-cc4-live-{}.kinewright",
        std::process::id()
    ))));
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let listed = invoke_capability(&client, "list_look_assets", json!({})).await;
    assert_eq!(listed.is_error, Some(false));
    let listed = listed.structured_content.as_ref().unwrap().clone();
    let revision = listed["timeline_revision"].as_u64().unwrap();
    assert_eq!(revision, 0);
    assert_eq!(listed["store_root_known"], true);
    assert_eq!(listed["assets"][0]["lut_asset_id"], 1);
    assert_eq!(listed["assets"][0]["sha256"], warm.pinned_sha256());
    assert_eq!(listed["assets"][0]["provenance"]["kind"], "builtin");
    assert_eq!(listed["assets"][0]["availability"]["kind"], "verified");
    assert_eq!(listed["assets"][0]["referenced_by"], json!([]));

    // A stale revision fails closed before anything is prepared.
    let stale = invoke_capability(
        &client,
        "plan_creative_look",
        json!({"expected_revision": revision + 9, "clip_id": 1, "lut_asset_id": 1}),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));

    let plan = invoke_capability(
        &client,
        "plan_creative_look",
        json!({
            "expected_revision": revision,
            "clip_id": 1,
            "lut_asset_id": 1,
            "mix_basis_points": 6_500
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false));
    let plan = plan
        .structured_content
        .as_ref()
        .expect("plan_creative_look must publish exact operations")
        .clone();
    assert_eq!(plan["applied"], false);
    assert_eq!(plan["evidence_only"], true);
    assert_eq!(plan["kind"], "creative_look");
    assert_eq!(plan["role"], "creative");
    assert_eq!(plan["color_stage"], "look");
    assert_eq!(plan["created_new_node"], true);
    // The clip already carries one correction node, so the look goes after it.
    assert_eq!(plan["insert_index"], 1);
    assert_eq!(plan["existing_color_node_count"], 1);
    assert_eq!(plan["lut_asset"]["title"], warm.title());
    assert_eq!(plan["lut_asset"]["sha256"], warm.pinned_sha256());
    assert_eq!(plan["lut_asset"]["availability"]["kind"], "verified");
    let target_effect_id = plan["target_effect_id"].as_u64().unwrap();
    assert_eq!(
        query_document(&core).tracks[0].clips[0].effects.len(),
        1,
        "planning must not apply anything"
    );

    let prepared = prepare_plan(&client, revision, plan["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    let committed = client
        .call_tool(commit_request(revision, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));

    let after = query_document(&core);
    let effects = &after.tracks[0].clips[0].effects;
    assert_eq!(effects.len(), 2);
    assert_eq!(effects[0].name, "primary_correction");
    assert_eq!(effects[1].name, "creative_look");
    assert_eq!(effects[1].id.0, target_effect_id);
    assert_eq!(
        effects[1].parameters["lut_asset_id"],
        ParamValue::Integer(1)
    );
    assert_eq!(
        effects[1].parameters["mix_basis_points"],
        ParamValue::Integer(6_500)
    );

    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    assert_eq!(context["timeline_revision"].as_u64().unwrap(), revision + 1);
    let nodes = context["clips"][0]["color_nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[1]["kind"], "creative_look");
    assert_eq!(nodes[1]["stage_index"], 1);
    assert_eq!(nodes[1]["lut_asset_id"], 1);
    assert_eq!(nodes[1]["lut_sha256"], warm.pinned_sha256());
    assert_eq!(nodes[1]["lut_availability"]["kind"], "verified");
    assert_eq!(nodes[1]["input_encoding"], "display709");
    assert_eq!(nodes[1]["mix_basis_points"], 6_500);
    assert_eq!(nodes[1]["active"], true);

    // The asset now reports the node that references it.
    let listed = invoke_capability(&client, "list_look_assets", json!({})).await;
    let listed = listed.structured_content.as_ref().unwrap();
    assert_eq!(
        listed["assets"][0]["referenced_by"],
        json!([{"clip_id": 1, "effect_id": target_effect_id}])
    );

    let refused = prepare_plan(
        &client,
        revision + 1,
        json!([{"add_lut_asset": {"asset": warm.to_lut_asset(kinewright_core::LutAssetId(2))}}]),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(
        refused.content[0].as_text().unwrap().text,
        "edit plan contains an unsupported operation: AddLutAsset is only available through import_lut_asset, which parses, hashes, and stores the .cube bytes before registering the record"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC4 §8, §9: `convert_legacy_look` is the submittable form of the
/// `legacy_look_conversions` evidence, over the live transport.
///
/// The published batch opens with `AddLutAsset` whenever the built-in is not
/// registered yet, and `AddLutAsset` is refused on every plan path by design,
/// so before this capability existed the `ready` status named a batch no agent
/// could send.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc4_convert_legacy_look_submits_the_batch_the_evidence_publishes() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let mut document = single_clip_document(asset);
    let legacy_look = |id: u64, intensity: i64| Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(id),
        name: "look_lut".to_owned(),
        parameters: [
            ("preset_token".to_owned(), ParamValue::Integer(2)),
            (
                "intensity_percent".to_owned(),
                ParamValue::Integer(intensity),
            ),
        ]
        .into_iter()
        .collect(),
        keyframes: std::collections::BTreeMap::default(),
    };
    document.tracks[0].clips[0].effects = vec![legacy_look(1, 75), legacy_look(2, 100)];
    document
        .validate()
        .expect("the seeded legacy stack is valid");

    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap().clone();
    let revision = context["timeline_revision"].as_u64().unwrap();
    let conversion = &context["legacy_look_conversions"][0];
    assert_eq!(conversion["status"], "ready");
    assert_eq!(conversion["builtin_name"], "cool");
    assert_eq!(conversion["mix_basis_points"], 7_500);
    assert_eq!(conversion["operations"].as_array().unwrap().len(), 2);
    assert!(
        conversion["recovery_action"]
            .as_str()
            .unwrap()
            .contains("convert_legacy_look"),
        "{conversion}"
    );

    let refused = prepare_plan(&client, revision, conversion["operations"].clone()).await;
    assert_eq!(refused.is_error, Some(true));
    assert!(
        refused.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("import_lut_asset")
    );

    // A stale revision fails closed, structurally.
    let stale = invoke_capability(
        &client,
        "convert_legacy_look",
        json!({"expected_revision": revision + 9, "clip_id": 1, "effect_id": 1}),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));
    assert_eq!(
        stale.structured_content.as_ref().unwrap()["code"],
        "revision_conflict"
    );
    assert!(query_document(&core).lut_assets.is_empty());

    let converted = invoke_capability(
        &client,
        "convert_legacy_look",
        json!({"expected_revision": revision, "clip_id": 1, "effect_id": 1}),
    )
    .await;
    assert_eq!(converted.is_error, Some(false), "{:?}", converted.content);
    let converted = converted.structured_content.as_ref().unwrap();
    assert_eq!(converted["applied"], true);
    assert_eq!(converted["bit_identical_to_legacy"], false);
    assert_eq!(converted["conversion"]["source"], "builtin");
    assert_eq!(converted["conversion"]["reused_existing_asset"], false);
    assert_eq!(converted["timeline_revision"], revision + 1);
    assert_eq!(converted["lut_asset"]["availability"]["kind"], "verified");

    let after = query_document(&core);
    assert_eq!(after.lut_assets.len(), 1);
    assert_eq!(
        after.lut_assets[0].sha256,
        kinewright_media::BuiltinLook::Cool.pinned_sha256()
    );
    let effects = &after.tracks[0].clips[0].effects;
    assert_eq!(effects.len(), 2);
    assert_eq!(effects[0].name, "creative_look");
    assert_eq!(effects[0].id, EffectId(1));
    assert_eq!(
        effects[0].parameters["mix_basis_points"],
        ParamValue::Integer(7_500)
    );

    let plain = prepare_plan(
        &client,
        revision + 1,
        json!([{"convert_legacy_look": {
            "clip": 1,
            "effect": 2,
            "lut_asset": 1,
            "mix_basis_points": 10_000
        }}]),
    )
    .await;
    assert_eq!(plain.is_error, Some(false), "{:?}", plain.content);
    let committed = client
        .call_tool(commit_request(revision + 1, &plain))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));

    // Nothing is left to convert, and the tool refuses a managed node.
    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    assert_eq!(
        context["legacy_look_conversions"],
        json!([]),
        "the legacy stages are gone"
    );
    let again = invoke_capability(
        &client,
        "convert_legacy_look",
        json!({"expected_revision": revision + 2, "clip_id": 1, "effect_id": 1}),
    )
    .await;
    assert_eq!(again.is_error, Some(true));
    assert_eq!(
        again.structured_content.as_ref().unwrap()["code"],
        "not_a_legacy_look"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC4 §2.2, §8: a branch server started with the project session's
/// saved-project-path handle can resolve an imported asset's availability.
///
/// A branch started with a fresh `None` handle is store-blind on a saved
/// project: every imported asset reports `unknown_no_store`.
#[tokio::test(flavor = "multi_thread")]
async fn cc4_branch_server_with_the_project_path_handle_resolves_imported_availability() {
    let directory =
        std::env::temp_dir().join(format!("kinewright-cc4-branch-{}", std::process::id()));
    std::fs::create_dir_all(&directory).unwrap();
    let project = directory.join("branch.kinewright");
    let source = directory.join("warm.cube");
    std::fs::write(
        &source,
        kinewright_media::BuiltinLook::Warm.canonical_text(),
    )
    .unwrap();
    let store = kinewright_media::LutStore::for_project(&project).unwrap();
    let imported = store.import_lut_asset(&source).unwrap();

    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let mut document = single_clip_document(asset);
    document.lut_assets = vec![imported.into_lut_asset(kinewright_core::LutAssetId(1))];
    document.validate().expect("the imported record is valid");

    let blind_core = Core::for_test(document.clone()).unwrap();
    let blind = McpServer::start_isolated(blind_core, media.clone(), media.clone()).unwrap();
    let blind_client =
        ().serve(StreamableHttpClientTransport::from_uri(blind.endpoint()))
            .await
            .unwrap();
    let listed = invoke_capability(&blind_client, "list_look_assets", json!({})).await;
    let listed = listed.structured_content.as_ref().unwrap();
    assert_eq!(listed["store_root_known"], false);
    assert_eq!(
        listed["assets"][0]["availability"]["kind"],
        "unknown_no_store"
    );
    blind_client.cancel().await.unwrap();
    blind.shutdown();

    // Sharing the session's handle resolves it.
    let handle = Arc::new(std::sync::RwLock::new(Some(project.clone())));
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start_isolated_with_project_path(
        core,
        media.clone(),
        media,
        Arc::clone(&handle),
    )
    .unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let listed = invoke_capability(&client, "list_look_assets", json!({})).await;
    let listed = listed.structured_content.as_ref().unwrap();
    assert_eq!(listed["store_root_known"], true);
    assert_eq!(listed["assets"][0]["availability"]["kind"], "verified");
    assert_eq!(
        listed["assets"][0]["recovery_action"],
        json!(null),
        "a verified asset needs no recovery"
    );

    *handle.write().unwrap() = None;
    let listed = invoke_capability(&client, "list_look_assets", json!({})).await;
    assert_eq!(
        listed.structured_content.as_ref().unwrap()["store_root_known"],
        false
    );

    client.cancel().await.unwrap();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&directory);
}

/// CC4 §8: a LUT node is proofed by the real managed renderer, which refuses
/// with a typed `missing_lut_asset` when the asset's bytes are not published
/// rather than rendering a look-free frame.
///
/// The asset is deliberately *imported*: a built-in is baked in this binary and
/// resolves from the document alone, so only an imported asset — whose bytes
/// live in the project store the application publishes — can still be
/// unresolvable here. The agent server never publishes them, so this is the
/// honest failure an agent sees, and it is a render-stage refusal rather than a
/// pre-render short circuit.
#[tokio::test(flavor = "multi_thread")]
async fn cc4_render_color_proof_reports_the_unpublished_lut_asset_from_the_real_renderer() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let warm = kinewright_media::BuiltinLook::Warm;
    let mut unpublished = warm.to_lut_asset(kinewright_core::LutAssetId(1));
    unpublished.title = "Unpublished look".to_owned();
    unpublished.source = kinewright_core::LutAssetSource::Imported {
        source_path: "/looks/unpublished.cube".to_owned(),
    };
    let mut document = single_clip_document(asset);
    document.lut_assets = vec![unpublished];
    document.tracks[0].clips[0].effects = vec![Effect {
        enabled: true,
        enabled_curve: None,
        id: EffectId(1),
        name: "creative_look".to_owned(),
        parameters: [("lut_asset_id".to_owned(), ParamValue::Integer(1))]
            .into_iter()
            .collect(),
        keyframes: std::collections::BTreeMap::default(),
    }];
    document
        .validate()
        .expect("the CC4 stack is a valid document");

    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let refused = invoke_capability(
        &client,
        "render_color_proof",
        json!({
            "expected_revision": 0,
            "clip_id": 1,
            "timecode": 5,
            "effect_id": 1,
            "look_comparison": "after"
        }),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    let structured = refused.structured_content.as_ref().unwrap();
    assert_eq!(structured["code"], "missing_lut_asset");
    let details = &structured["details"];
    assert_eq!(details["field"], "lut_asset_id");
    assert_eq!(details["observed"], 1);
    assert_eq!(details["lut_asset_id"], 1);
    assert_eq!(details["effect_id"], 1);
    assert_eq!(details["lut_title"], "Unpublished look");
    assert_eq!(details["lut_sha256"], warm.pinned_sha256());
    assert!(
        details["allowed"].is_string(),
        "the refusal names what would have been accepted: {details}"
    );
    assert!(
        details["recovery_action"]
            .as_str()
            .is_some_and(|action| action.contains("list_look_assets")),
        "{details}"
    );
    assert_eq!(details["stage"], "after");
    assert!(
        details["availability"].is_object(),
        "the live availability travels with the refusal: {details}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn cc2_scope_tools_are_read_only_over_the_live_endpoint() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(two_shot_color_document(&asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let before = query_document(&core);
    let revision = invoke_capability(&client, "get_color_context", json!({}))
        .await
        .structured_content
        .as_ref()
        .unwrap()["timeline_revision"]
        .as_u64()
        .unwrap();

    let scopes = invoke_capability(
        &client,
        "get_video_scopes_v2",
        json!({"expected_revision": revision, "timecode": 5}),
    )
    .await;
    assert_eq!(scopes.is_error, Some(false));
    let scopes = scopes.structured_content.as_ref().unwrap();
    assert_eq!(scopes["full_resolution"], true);
    assert_eq!(scopes["stage"], "monitoring_post_composite");
    // The typed core evidence is the single source of truth for grids.
    assert!(scopes["core_evidence"]["waveform"].is_object());
    assert!(scopes.get("waveform").is_none());

    let analysis = invoke_capability(
        &client,
        "analyze_color_shot",
        json!({"expected_revision": revision, "clip_id": 1}),
    )
    .await;
    assert_eq!(analysis.is_error, Some(false));
    let analysis = analysis.structured_content.as_ref().unwrap();
    assert_eq!(analysis["applied"], false);
    assert_eq!(analysis["full_resolution"], true);
    assert_eq!(analysis["grids_omitted"], true);
    assert!(
        serde_json::to_vec(analysis).unwrap().len() < 20_000,
        "analyze_color_shot must stay compact by default"
    );

    let matched = invoke_capability(
        &client,
        "plan_shot_match",
        json!({
            "expected_revision": revision,
            "reference_clip_id": 1,
            "candidate_clip_ids": [2]
        }),
    )
    .await;
    assert_eq!(matched.is_error, Some(false));
    let matched = matched.structured_content.as_ref().unwrap();
    assert_eq!(matched["applied"], false);
    assert_eq!(matched["full_resolution"], true);
    assert_eq!(matched["candidate_limit"], 16);
    assert!(matched["editable_operations"].is_array());

    assert_eq!(
        query_document(&core),
        before,
        "CC2 evidence tools must never mutate the timeline"
    );
    assert_eq!(
        invoke_capability(&client, "get_color_context", json!({}))
            .await
            .structured_content
            .as_ref()
            .unwrap()["timeline_revision"]
            .as_u64()
            .unwrap(),
        revision,
        "read-only scope tools must leave the revision unchanged"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC6 §11.2.18: `get_color_qc` measures the working stage, publishes evidence
/// only, is revision-gated without *requiring* a revision, refuses a skin check
/// with no region, refuses a frame the project does not have, and offers no
/// resolution knob of any spelling.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc6_get_color_qc_is_evidence_only_and_revision_gated() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let duration = asset.duration.0;
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let before = query_document(&core);
    let revision = invoke_capability(&client, "get_color_context", json!({}))
        .await
        .structured_content
        .as_ref()
        .unwrap()["timeline_revision"]
        .as_u64()
        .unwrap();

    let opened = client
        .call_tool(
            CallToolRequestParams::new("get_capability")
                .with_arguments(json!({"name": "get_color_qc"}).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(opened.is_error, Some(false));
    let opened = opened.structured_content.as_ref().unwrap();
    assert_eq!(opened["capability"]["kind"], "inspector");
    let properties = opened["input_schema"]["properties"].as_object().unwrap();
    for absent in ["resolution", "proxy_sampling", "max_width"] {
        assert!(
            !properties.contains_key(absent),
            "get_color_qc must not carry {absent}: {opened}"
        );
    }
    for present in ["roi", "matte_region", "checks", "delivery_bit_depth"] {
        assert!(properties.contains_key(present), "missing {present}");
    }

    // A stale revision is the uniform envelope, refused before any render.
    let stale = invoke_capability(
        &client,
        "get_color_qc",
        json!({"expected_revision": revision + 7, "timecode": 5}),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));
    let stale_body = stale.structured_content.as_ref().unwrap();
    assert_eq!(stale_body["code"], "stale_revision");
    assert_eq!(stale_body["applied"], false);
    assert_eq!(stale_body["evidence_only"], true);
    assert_eq!(stale_body["details"]["expected_revision"], revision + 7);
    assert_eq!(stale_body["details"]["actual_revision"], revision);

    let unscoped_skin = invoke_capability(
        &client,
        "get_color_qc",
        json!({"timecode": 5, "checks": ["skin"]}),
    )
    .await;
    assert_eq!(unscoped_skin.is_error, Some(true));
    let unscoped_body = unscoped_skin.structured_content.as_ref().unwrap();
    assert_eq!(unscoped_body["code"], "color_qc_region_required");
    assert_eq!(unscoped_body["details"]["field"], "checks");

    assert!(duration > 0);
    for (field, request) in [
        ("timecode", json!({"timecode": -1})),
        ("timecode", json!({"timecode": duration})),
        ("frame", json!({"frame": duration + 1_000})),
    ] {
        let refused = invoke_capability(&client, "get_color_qc", request.clone()).await;
        assert_eq!(refused.is_error, Some(true), "{request} must be refused");
        let body = refused.structured_content.as_ref().unwrap();
        assert_eq!(body["code"], "color_qc_frame_out_of_range", "{body}");
        assert_eq!(body["applied"], false);
        assert_eq!(body["evidence_only"], true);
        assert_eq!(body["details"]["field"], field, "{body}");
        assert_eq!(body["details"]["allowed"], format!("0..{duration}"));
    }
    let last = invoke_capability(&client, "get_color_qc", json!({"timecode": duration - 1})).await;
    assert_ne!(
        last.structured_content.as_ref().unwrap()["code"],
        json!("color_qc_frame_out_of_range"),
        "the last project frame must not be refused as out of range"
    );

    for budget in [0, 17] {
        let refused = invoke_capability(
            &client,
            "get_color_qc",
            json!({"timecode": 5, "max_nodes": budget}),
        )
        .await;
        assert_eq!(refused.is_error, Some(true), "max_nodes={budget}");
        let body = refused.structured_content.as_ref().unwrap();
        assert_eq!(body["code"], "color_qc_node_budget_exceeded", "{body}");
        assert_eq!(body["details"]["field"], "max_nodes");
        assert_eq!(body["details"]["observed"], budget.to_string());
    }

    let report = invoke_capability(&client, "get_color_qc", json!({"timecode": 5})).await;
    let body = report.structured_content.as_ref().unwrap();
    if report.is_error == Some(true) {
        assert!(
            std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
                .ok()
                .as_deref()
                == Some("1"),
            "get_color_qc refused: {body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to accept an \
             unavailable working proof on a machine with no usable adapter."
        );
        assert_eq!(body["code"], "working_proof_unavailable");
        assert_eq!(body["applied"], false);
        assert_eq!(body["evidence_only"], true);
        assert_eq!(body["details"]["field"], "working_proof");
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a working \
             proof; get_color_qc's measured report was not exercised."
        );
    } else {
        let text = report.content[0].as_text().unwrap().text.clone();
        assert!(
            text.contains("stage=working_linear_post_composite,"),
            "the stage must not arrive quoted: {text}"
        );
        assert!(text.contains("project frame 5;"), "{text}");
        assert!(!text.contains('"'), "{text}");

        assert_eq!(body["evidence_only"], true);
        assert_eq!(body["applied"], false);
        assert_eq!(body["stage"], "working_linear_post_composite");
        assert_eq!(body["full_resolution"], true);
        assert_eq!(body["timeline_revision"], revision);
        let qc = &body["report"];
        assert_eq!(qc["stage"], "working_linear_post_composite");
        assert_eq!(qc["full_resolution"], true);
        assert_eq!(qc["evidence_only"], true);
        assert_eq!(qc["project_frame"], 5);
        assert_eq!(qc["delivery_bit_depth"], 8);
        // §3.1: the composite target is opaque by construction at this stage.
        assert_eq!(qc["transparent_pixel_count"], 0);
        assert_eq!(qc["raster"], json!([320, 180]));
        assert_eq!(qc["visible_pixel_count"], json!(320 * 180));
        assert_eq!(qc["region"]["region_pixel_count"], json!(320 * 180));
        assert!(qc["range"].is_object());
        assert!(qc["gamut"].is_object());
        assert_eq!(
            qc["tags"]["tag_source"], "materialised_export_settings",
            "get_color_qc is always pre-export tag mode: {qc}"
        );
        assert!(
            qc["tags"]["not_representable"]
                .as_array()
                .unwrap()
                .is_empty()
        );
        assert_eq!(qc["tags"]["conforming"], true);
        assert_eq!(qc["skin"], json!(null));
        assert_eq!(qc["nodes"], json!(null));
        let assumptions = body["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|assumption| assumption.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(assumptions.len(), 6, "{assumptions:#?}");
        assert!(assumptions[0].starts_with("Measured at working_linear_post_composite"));
        assert!(assumptions[1].starts_with("Always full resolution."));
        assert!(assumptions[2].contains("alpha is 1 everywhere"));
        assert!(
            assumptions[3].contains("eight lane (8 bits)"),
            "{assumptions:#?}"
        );
        assert!(assumptions[4].contains("pre-export mode"));
        assert!(assumptions[5].starts_with("Evidence only."));
        assert!(
            !assumptions
                .iter()
                .any(|assumption| assumption.contains("Per-node attribution")),
            "per_node is never a default: {assumptions:#?}"
        );
        assert!(
            !assumptions
                .iter()
                .any(|assumption| assumption.contains("skin")
                    && !assumption.contains("pre-export mode")),
            "no skin assumption without a skin check: {assumptions:#?}"
        );
        assert!(body["exceptions"].is_array());
        assert_eq!(qc["provenance"]["engine"], "kinewright_color_qc_v1");

        let scoped = invoke_capability(
            &client,
            "get_color_qc",
            json!({
                "timecode": 5,
                "checks": ["range", "gamut", "skin"],
                "roi": {
                    "x_basis_points": 2_500,
                    "y_basis_points": 2_500,
                    "width_basis_points": 5_000,
                    "height_basis_points": 5_000
                }
            }),
        )
        .await;
        assert_eq!(
            scoped.is_error,
            Some(false),
            "{:?}",
            scoped.structured_content
        );
        let scoped = scoped.structured_content.as_ref().unwrap();
        assert!(scoped["report"]["skin"].is_object());
        assert_eq!(scoped["report"]["tags"], json!(null));
        assert_eq!(scoped["report"]["visible_pixel_count"], json!(160 * 90));
        assert_eq!(
            scoped["report"]["region"]["region_pixel_count"],
            json!(160 * 90)
        );
        // Dropping `tags` and adding `skin` swaps exactly one assumption.
        let scoped_assumptions = scoped["assumptions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|assumption| assumption.as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(scoped_assumptions.len(), 6, "{scoped_assumptions:#?}");
        assert!(
            !scoped_assumptions
                .iter()
                .any(|assumption| assumption.contains("pre-export mode")),
            "no tag assumption without a tag check: {scoped_assumptions:#?}"
        );
        assert_eq!(
            scoped_assumptions[4],
            kinewright_core::SKIN_DIAGNOSTIC_BOUNDARY
        );
    }

    // Whatever branch ran, nothing moved.
    assert_eq!(
        query_document(&core),
        before,
        "get_color_qc must never mutate the timeline"
    );
    assert_eq!(
        invoke_capability(&client, "get_color_context", json!({}))
            .await
            .structured_content
            .as_ref()
            .unwrap()["timeline_revision"]
            .as_u64()
            .unwrap(),
        revision,
        "an evidence-only measurement must leave the revision unchanged"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC6 §11.2.16 (agent half): `get_video_scopes_v2` publishes a typed pointer
/// at `get_color_qc` where it used to publish a fabricated zero, and the
/// working stage is refused by the CC2 scope engine.
#[tokio::test(flavor = "multi_thread")]
async fn cc6_video_scopes_v2_points_at_get_color_qc_instead_of_a_fabricated_zero() {
    let generated = managed_color_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let scopes = invoke_capability(&client, "get_video_scopes_v2", json!({"timecode": 5})).await;
    assert_eq!(
        scopes.is_error,
        Some(false),
        "{:?}",
        scopes.structured_content
    );
    let scopes = scopes.structured_content.as_ref().unwrap();
    assert_eq!(
        scopes["provenance"]["stage_measured"],
        "monitoring_post_composite"
    );
    let gamut = &scopes["gamut"];
    assert_eq!(gamut["measured"], false);
    assert_eq!(gamut["code"], "gamut_requires_working_stage");
    assert_eq!(gamut["stage_required"], "working_linear_post_composite");
    assert_eq!(gamut["tool"], "get_color_qc");
    assert!(
        gamut["definition"]
            .as_str()
            .is_some_and(|definition| definition.contains("display-clamped")),
        "{gamut}"
    );
    let gamut = gamut.as_object().unwrap();
    assert!(!gamut.contains_key("out_of_range_pixels"));
    assert!(!gamut.contains_key("out_of_range_basis_points"));

    let working = invoke_capability(
        &client,
        "get_video_scopes_v2",
        json!({"stage": "working_linear_post_composite", "timecode": 5}),
    )
    .await;
    assert_eq!(working.is_error, Some(true));
    let working = working.structured_content.as_ref().unwrap();
    assert_eq!(working["code"], "unsupported_stage");
    assert_eq!(working["applied"], false);
    assert_eq!(working["details"]["stage"], "working_linear_post_composite");
    assert_eq!(
        working["details"]["supported_stages"][0],
        "monitoring_post_composite"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

fn edit_plan_document() -> Document {
    let asset = MediaAsset {
        remote_locator: None,
        id: AssetId(1),
        path: PathBuf::from("fixture.mp4"),
        name: "fixture".to_owned(),
        duration: TimeCode(60),
        fps: Rational::new(30, 1).unwrap(),
        kind: MediaKind::Video,
        resolution: Some((320, 180)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    Document {
        investigator: None,
        imported_from: Vec::new(),
        motion_tracks: std::collections::BTreeMap::new(),
        composites: Vec::new(),
        opened: None,
        catalog: kinewright_core::MediaCatalog::default(),
        audio_mix: kinewright_core::AudioMix::default(),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(1),
                asset: asset.id,
                source_range: TimeCode::ZERO..TimeCode(60),
                content: kinewright_core::ClipContent::Media,
                timeline_start: TimeCode::ZERO,
                effects: Vec::new(),
                transition_in: None,
                link: None,
                picture_only: false,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
                track_matte: None,
                parent: None,
                time_remap: None,
            }],
        }],
        media_pool: vec![asset],
        markers: Vec::new(),
        fps: Rational::new(30, 1).unwrap(),
        resolution: (320, 180),
        duration: TimeCode(60),
        color_context: kinewright_core::ColorContext::default(),
        lut_assets: Vec::new(),
        model_assets: Vec::new(),
        blender_scenes: Vec::new(),
    }
}

async fn invoke_capability(
    client: &rmcp::Peer<RoleClient>,
    name: &str,
    arguments: serde_json::Value,
) -> CallToolResult {
    client
        .call_tool(
            CallToolRequestParams::new("invoke_capability").with_arguments(
                json!({"name": name, "arguments": arguments})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap()
}

async fn prepare_plan(
    client: &RunningService<RoleClient, ()>,
    expected_revision: u64,
    operations: serde_json::Value,
) -> CallToolResult {
    client
        .call_tool(
            CallToolRequestParams::new("prepare_edit_plan").with_arguments(
                json!({
                    "expected_revision": expected_revision,
                    "operations": operations
                })
                .as_object()
                .unwrap()
                .clone(),
            ),
        )
        .await
        .unwrap()
}

fn commit_request(expected_revision: u64, prepared: &CallToolResult) -> CallToolRequestParams {
    let plan_id = prepared
        .structured_content
        .as_ref()
        .expect("prepared plans must return structured content")["plan_id"]
        .clone();
    CallToolRequestParams::new("commit_edit_plan").with_arguments(
        json!({
            "plan_id": plan_id,
            "expected_revision": expected_revision
        })
        .as_object()
        .unwrap()
        .clone(),
    )
}

fn query_document(core: &Core) -> Document {
    let Event::QueryResult(QueryResult::Document(document)) =
        core.request(Command::Query(Query::Document)).unwrap()
    else {
        panic!("expected document query result");
    };
    (*document).clone()
}

async fn resolve_plan_confirmation(broker: kinewright_agent::ConfirmationBroker, approve: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    loop {
        if let Some(request) = broker.pending_requests().into_iter().next() {
            assert_eq!(request.tool_name, "apply_edit_plan");
            assert_eq!(
                request.description,
                "Plan removes 1 clip and 1 track - approve?"
            );
            if approve {
                assert!(broker.approve(request.id));
            } else {
                assert!(broker.reject(request.id, "keep the original timeline"));
            }
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "plan confirmation was not published"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

use kinewright_core::{
    NormalizedRoi, Operation, SCOPE_BASIS_POINTS, apply_batch,
    cc7_scenarios::{
        CC7_C2_OVER_RANGE_BASIS_POINTS_REPORTED, CC7_C2_OVER_RANGE_PIXELS_REPORTED,
        CC7_CANDIDATE_CLIP_ID, CC7_CHART_BAND_ROI, CC7_DEEP_SHADOW_RECT, CC7_DEEP_SHADOW_ROI,
        CC7_F_KEYFRAMED_PARAMETERS, CC7_LOG_CUBE_SIZE, CC7_LOG_FIRST_PERCENTILE_MIN_CODE16,
        CC7_LOG_P99_MAX_CODE16, CC7_LOOK_DEEP_SHADOW_OUT_OF_GAMUT_PIXELS,
        CC7_LOOK_MIX_BASIS_POINTS, CC7_LUT_ASSET_ID, CC7_MATCH_PROPOSAL_B, CC7_MATCH_PROPOSAL_C1,
        CC7_MATCH_PROPOSAL_C2, CC7_PRODUCT_PATCH_PIXEL_COUNT, CC7_PRODUCT_RED_ROI,
        CC7_REFERENCE_CLIP_ID, CC7_SECONDARY_SATURATION_PERCENT, CC7_SINGLE_CLIP_ID,
        CC7_SKIN_BAND_ROI, CC7_SKIN_IN_BAND_EXACT_BASIS_POINTS,
        CC7_TRACK_ANALYTIC_CENTRES_BASIS_POINTS, CC7_TRACK_EXPECTED_LOW_CONFIDENCE_FRAMES,
        CC7_TRACK_F2_SAMPLE_FRAMES, CC7_TRACK_F2_STEP_FRAMES, CC7_TRACK_MAX_WIDTH,
        CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS, CC7_TRACK_OBSERVED_CENTRES_BASIS_POINTS,
        CC7_TRACK_OBSERVED_CONFIDENCE_BASIS_POINTS, CC7_TRACK_RANGE_END_LOCAL_FRAME,
        CC7_TRACK_RANGE_START_LOCAL_FRAME, CC7_TRACK_SEARCH_RADIUS_PERCENT,
        CC7_TRACK_SEEDED_WINDOW_CENTRE_BASIS_POINTS,
        CC7_TRACK_SEEDED_WINDOW_HALF_HEIGHT_BASIS_POINTS,
        CC7_TRACK_SEEDED_WINDOW_HALF_WIDTH_BASIS_POINTS, CC7_TRACK_STEP_FRAMES,
        CC7_TRACK_SURVIVING_SAMPLE_FRAMES, CC7_TRACK_TOLERANCE_BASIS_POINTS, Cc7Camera,
        Cc7Scenario, cc7_canonical_operations, cc7_lut_backed_canonical_operations,
        cc7_track_keyframe_centres, cc7_tracking_sample_frames,
    },
};
use kinewright_media::cc7_sources::{
    cc7_camera_source, cc7_log_source, cc7_tracked_source, write_log_like_inverse_cube,
};

/// The default `MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS` (`server.rs:11192-11204`,
/// `pub(crate)` in the agent crate and therefore unreachable from an
/// integration test). Restated here with its owner, exactly as CC7 §2.7's
/// R-M2 transcription rule allows, because CC7 §4(f)(1) asserts the CC7 floor
/// is **not** this number and that this number drops nothing.
const CC7_DEFAULT_MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS: i64 = 5_000;

/// `MATTE_TRACK_MINIMUM_SAMPLES` (`server.rs:11204`), the number of surviving
/// observations `track_matte_window` needs before it will publish a curve.
/// Private to the agent crate, so — like the floor above — it is restated here
/// with its owner rather than written as a bare literal inside the (f2) gate.
const CC7_MATTE_TRACK_MINIMUM_SAMPLES: i64 = 2;

/// The descriptor bound one CC1 `primary_correction` control offers, which is
/// exactly what `primary_parameter_bounds` (`color_scopes.rs:1786-1794`) reads
/// and therefore what `proposal_details[..].{min,max}` must publish. CC7 §4(b)(2)
/// asks for `-100 / 100` on `temperature_percent`; taking it from the
/// descriptor rather than from the clamped value means a descriptor change and
/// a clamp change cannot move together and cancel (R2 minor 1/2).
fn cc7_primary_bounds(name: &str) -> (i64, i64) {
    let parameter = kinewright_core::effect_descriptor("primary_correction")
        .and_then(|descriptor| descriptor.parameter(name))
        .unwrap_or_else(|| panic!("{name} is a registered primary_correction control"));
    (parameter.min, parameter.max)
}

/// CC7 §2.3.4: two clips on one video track referencing **two distinct
/// encodes**, never one asset split in half. `two_shot_color_document`
/// (`:489`) is colorimetrically vacuous and CC7 does not reuse it.
fn cc7_two_clip_document(reference: MediaAsset, candidate: MediaAsset) -> Document {
    let reference_duration = reference.duration;
    let candidate_duration = candidate.duration;
    let mut document = single_clip_document(reference);
    let mut second = document.tracks[0].clips[0].clone();
    second.id = CC7_CANDIDATE_CLIP_ID;
    second.asset = candidate.id;
    second.source_range = TimeCode::ZERO..candidate_duration;
    second.timeline_start = reference_duration;
    document.tracks[0].clips.push(second);
    document.media_pool.push(candidate);
    document.duration = TimeCode(reference_duration.0 + candidate_duration.0);
    document
        .validate()
        .expect("the CC7 two-clip document is valid");
    document
}

/// CC7 §5.1(4): the canonical document is `operations` applied to the same
/// base the live server started from, by Core's own `apply_batch`.
fn cc7_canonical_document(base: &Document, operations: &[Operation]) -> Document {
    let mut expected = base.clone();
    apply_batch(&mut expected, operations)
        .expect("the canonical batch is accepted by core in order");
    expected
}

/// CC7 errata D-E1: `plan_primary_correction` emits `AddEffect` carrying
/// **all ten** non-matte CC1 controls at their descriptor neutrals
/// (`color_status.rs:1529-1540`, `:1598-1610`) and only then `SetEffectParam`
/// for the ones it moved, so a node the CC1/CC2 planners create stores seven
/// neutral controls §2.5's `InsertEffect` canonical batch does not — and it is
/// an `AddEffect`, not an `InsertEffect`. CC7 §5.1(4)'s equality is therefore
/// taken against the canonical document with exactly those descriptor neutrals
/// filled in. Nothing else is forgiven: every parameter the canonical batch
/// names still has to match exactly, and a stored value that is *not* the
/// descriptor's neutral still fails the comparison.
fn cc7_with_cc1_neutral_fill(mut document: Document, clip: ClipId) -> Document {
    let descriptor = kinewright_core::effect_descriptor("primary_correction")
        .expect("primary_correction is a registered effect");
    for track in &mut document.tracks {
        for target in track.clips.iter_mut().filter(|target| target.id == clip) {
            for effect in target
                .effects
                .iter_mut()
                .filter(|effect| effect.name == "primary_correction")
            {
                for parameter in descriptor
                    .parameters
                    .iter()
                    .filter(|parameter| !kinewright_core::is_matte_parameter(parameter.name))
                {
                    effect
                        .parameters
                        .entry(parameter.name.to_owned())
                        .or_insert(ParamValue::Integer(parameter.neutral));
                }
            }
        }
    }
    document
}

/// The current `timeline_revision`, read through `get_color_context`.
async fn cc7_revision(client: &RunningService<RoleClient, ()>) -> u64 {
    invoke_capability(client, "get_color_context", json!({}))
        .await
        .structured_content
        .as_ref()
        .expect("get_color_context publishes machine-readable status")["timeline_revision"]
        .as_u64()
        .unwrap()
}

/// CC7 §5.1(1): evidence-only, and nothing applied.
fn cc7_assert_evidence_only(body: &serde_json::Value, tool: &str) {
    assert_eq!(body["applied"], false, "{tool} must apply nothing: {body}");
    assert_eq!(
        body["evidence_only"], true,
        "{tool} must publish evidence_only: {body}"
    );
}

/// CC7 §5.1(2): a stale `expected_revision` is the typed refusal, before any
/// render.
async fn cc7_assert_stale_revision(
    client: &RunningService<RoleClient, ()>,
    tool: &str,
    arguments: serde_json::Value,
    revision: u64,
    stale: u64,
) {
    let refused = invoke_capability(client, tool, arguments).await;
    assert_eq!(
        refused.is_error,
        Some(true),
        "{tool} must refuse a stale revision"
    );
    let body = refused
        .structured_content
        .as_ref()
        .expect("a typed refusal carries structured content");
    assert_eq!(body["code"], "stale_revision", "{body}");
    assert_eq!(body["applied"], false, "{body}");
    assert_eq!(body["details"]["expected_revision"], stale, "{body}");
    assert_eq!(body["details"]["actual_revision"], revision, "{body}");
}

/// CC7 errata D-E2: the **CC4/CC5** planners (`plan_technical_lut`,
/// `plan_creative_look`, `plan_secondary_correction`, `track_matte_window`)
/// publish a revision conflict as `revision_conflict_text`
/// (`server.rs:13255-13259`), which is `error_text` — prose, no structured
/// body and no `code`. Only CC2's scope planners and `get_color_qc` publish
/// the typed `stale_revision` §5.1(2) names. This helper asserts the strongest
/// claim those tools actually make: `is_error == true`, both revisions named
/// in the message, and nothing applied.
async fn cc7_assert_stale_revision_prose(
    client: &RunningService<RoleClient, ()>,
    core: &Core,
    tool: &str,
    arguments: serde_json::Value,
    revision: u64,
    stale: u64,
) {
    let before = query_document(core);
    let refused = invoke_capability(client, tool, arguments).await;
    assert_eq!(
        refused.is_error,
        Some(true),
        "{tool} must refuse a stale revision"
    );
    let text = refused.content[0].as_text().unwrap().text.clone();
    assert!(
        text.contains("timeline revision conflict")
            && text.contains(&format!("expected {stale}"))
            && text.contains(&format!("actual {revision}")),
        "{tool} must name both revisions: {text}"
    );
    assert_eq!(&query_document(core), &before, "a refusal changes nothing");
}

/// A `plan_shot_match` / `analyze_color_shot` ROI, which is normalized
/// `0..=1` floats rather than basis points (`color_scopes.rs:175-191`).
fn cc7_scope_roi(roi: NormalizedRoi) -> serde_json::Value {
    let scale = f64::from(SCOPE_BASIS_POINTS);
    json!({
        "x": f64::from(roi.x_basis_points) / scale,
        "y": f64::from(roi.y_basis_points) / scale,
        "width": f64::from(roi.width_basis_points) / scale,
        "height": f64::from(roi.height_basis_points) / scale,
    })
}

/// A `get_color_qc` ROI, which *is* basis points (`color_qc_tool.rs`).
fn cc7_qc_roi(roi: NormalizedRoi) -> serde_json::Value {
    json!({
        "x_basis_points": roi.x_basis_points,
        "y_basis_points": roi.y_basis_points,
        "width_basis_points": roi.width_basis_points,
        "height_basis_points": roi.height_basis_points,
    })
}

/// The approval loop's own bookkeeping, read back on the test's thread.
///
/// A panic inside a `tokio::spawn`ed task whose `JoinHandle` is only ever
/// `abort()`ed is swallowed, so the loop asserts nothing itself: it *counts*
/// what it approved and what it refused to recognise, and the test asserts
/// both after the awaited call returns (R2 minor 7).
struct Cc7Approvals {
    task: tokio::task::JoinHandle<()>,
    approved: Arc<std::sync::atomic::AtomicUsize>,
    foreign: Arc<std::sync::atomic::AtomicUsize>,
}

impl Cc7Approvals {
    /// Assert the confirmation really was raised and approved — and that no
    /// *other* tool asked for one — then stop the loop.
    fn assert_approved_and_stop(&self, tool_name: &str) {
        use std::sync::atomic::Ordering;
        assert_eq!(
            self.foreign.load(Ordering::SeqCst),
            0,
            "only {tool_name} may raise a confirmation in this scenario"
        );
        assert!(
            self.approved.load(Ordering::SeqCst) >= 1,
            "{tool_name} must have raised a confirmation that this test approved"
        );
        self.task.abort();
    }
}

/// Approve every destructive-tool confirmation this scenario raises until the
/// task is aborted. `import_lut_asset` blocks on the broker
/// (`server.rs:1912`), so the approval has to run beside the awaited call.
fn cc7_approve_confirmations(
    broker: kinewright_agent::ConfirmationBroker,
    tool_name: &'static str,
) -> Cc7Approvals {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let approved = Arc::new(AtomicUsize::new(0));
    let foreign = Arc::new(AtomicUsize::new(0));
    let approved_counter = Arc::clone(&approved);
    let foreign_counter = Arc::clone(&foreign);
    let task = tokio::spawn(async move {
        loop {
            for request in broker.pending_requests() {
                if request.tool_name == tool_name {
                    if broker.approve(request.id) {
                        approved_counter.fetch_add(1, Ordering::SeqCst);
                    }
                } else {
                    foreign_counter.fetch_add(1, Ordering::SeqCst);
                    let _ = broker.approve(request.id);
                }
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    });
    Cc7Approvals {
        task,
        approved,
        foreign,
    }
}

/// CC7 §5.1(3)/(4): prepare the planner's exact operations, commit them, and
/// assert the revision advanced exactly once and the document is canonical.
async fn cc7_prepare_commit_and_compare(
    client: &RunningService<RoleClient, ()>,
    core: &Core,
    revision: u64,
    operations: serde_json::Value,
    expected: &Document,
) {
    let prepared = prepare_plan(client, revision, operations).await;
    assert_eq!(
        prepared.is_error,
        Some(false),
        "{:?}",
        prepared.structured_content
    );
    let committed = client
        .call_tool(commit_request(revision, &prepared))
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );
    assert_eq!(
        cc7_revision(client).await,
        revision + 1,
        "one committed plan must advance the revision exactly once"
    );
    assert_eq!(
        &query_document(core),
        expected,
        "the committed document must equal cc7_canonical_operations applied to the same base"
    );
}

/// CC7 §5.4: CC7 added no tool, so the served surface stays byte-for-byte
/// what CC6 published. AU1 §6.2 adds two internal tools — the generated
/// `set_track_mix` mutator and the `get_audio_levels` inspector — so the
/// registry counts move while the served seven do not. AU2 §4.2 Part A added
/// no tool at all: the registry stayed at 126 with 76 inspectors and only
/// descriptions grew, by the +8,165 B the registry figure records.
///
/// AU2 §6.4 Part B adds three: the generated `set_audio_master` and
/// `set_pan_law` mutators and the `get_audio_spectrum` inspector, so 52
/// generated operations + 77 inspectors = 129. The served seven still do not
/// move a byte, because none of them embeds the `Operation` schema and none
/// of the three is served.
///
/// AU3 §4.2 Part A (A16) adds one: the `get_audio_qc` inspector, registered
/// directly after `get_audio_spectrum`, so 52 + 78 = 130. Served: unchanged.
///
/// AU3 §6.4 Part B (B13) adds none — it grows `queue_export`'s arguments by one
/// boolean and rewrites three descriptions — so the counts hold at 52 + 78 and
/// the served quad is byte-identical for the eighth consecutive measurement.
///
/// AU4 §4.3 Part A (A19) adds two generated mutators, `set_clip_gain_envelope`
/// and `set_track_automation`, so 54 + 78 = 132. `INSPECTOR_TOOL_NAMES` does
/// not move in Part A, and neither does the served quad: the two new tools are
/// registry-only and the seven served tools embed no `Operation` schema, so
/// this is the ninth consecutive byte-identical measurement.
///
/// AU4 §6.3 Part B (B13) adds the two planners `plan_audio_ducking` and
/// `plan_clip_fades` to `INSPECTOR_TOOL_NAMES`, so 54 + 80 = 134 with the
/// generated count unchanged. The served quad does not move for the tenth
/// consecutive measurement: a planner is registry-only, reached through
/// `invoke_capability`, whose argument schema is generic.
///
/// AU5 §4.3 Part A (A18) adds one hand-written capability, the
/// `get_audio_repair` inspector, registered directly after `get_audio_qc`, so
/// 54 + 81 = 135 with the generated count unchanged: AU5 adds no `Operation`
/// variant, so `UNGENERATED_OPERATION_VARIANTS` and the 54 generated mutators
/// hold. The three new effect descriptors reach no input schema at all — the
/// `Operation` schema embeds `Effect.parameters` as an untyped map — so their
/// whole registry cost is `effect_documentation()`'s rows on the five spliced
/// effect tools, hatched down to one pattern sentence by §4.2 rule 78. The
/// served quad does not move for the eleventh consecutive measurement.
///
/// AU5 §5.9 Part B (B12) adds three hand-written capabilities — the two
/// planners `plan_dialogue_repair` and `plan_room_tone_fill`, and the
/// `capture_room_tone` Action — so 54 + 84 = 138, again with the generated
/// count unchanged, because Part B adds no `Operation` variant either: the
/// capture submits an ordinary `AddAsset`. It adds no effect descriptor
/// either, so `effect_documentation()` does not move a byte and R84's pattern
/// sentence naming `plan_dialogue_repair` — shipped in Part A, three commits
/// before the planner existed — is deliberately left exactly as it was. The
/// served quad does not move for the twelfth consecutive measurement.
///
/// AU6 §5.4 Part A adds **no** capability at all — it is an evaluation slice —
/// so the registry holds at 54 + 84 = 138 and the generated count cannot move:
/// AU6 adds no `Operation` variant, no tool and no effect descriptor. The one
/// product change Part A ships is an app-side `MixerChain` arm that emits the
/// **existing** `SetTrackAutomation`, which reaches no schema, and which does
/// not touch core's `AudioChain`. The served quad does not move for the
/// thirteenth consecutive measurement.
///
/// AU6 §7 Part B adds none either: the seventh eval suite, its assertion
/// variants and its audio evidence block all live in
/// `crates/kinewright-agent/src/eval.rs` and `src/bin/kinewright-eval.rs`,
/// neither of which is a capability. The served quad does not move for the
/// fourteenth consecutive measurement.
///
/// AU6 §13's agent/ledger follow-up adds no tool: it flips
/// `remove_audio_bus`'s `destructiveHint` to true (−1 B serialized) and
/// closes `QueueExportArgs` with `deny_unknown_fields` (+29 B input schema
/// on registry-only `queue_export`). The registry moves to 1,540,292 B /
/// 1,397,185 B / 120,458 B. The served quad does not move for the fifteenth
/// consecutive measurement.
///
/// IN1 Part A adds two **internal capabilities**, `get_incidents` and
/// `resolve_incident`, reached only through `invoke_capability`. The registry
/// therefore moves to 140 tools, of which `INSPECTOR_TOOL_NAMES` is 86, and
/// the served quad does not move for the sixteenth consecutive measurement,
/// because `served_tools()` filters `capability_tools()` by
/// `COMPACT_TOOL_NAMES` and IN1 touches neither that list nor `Operation`.
///
/// **Pin site 2 of 3 (`IN1b` §6.4 rules 7–8, erratum `IN1b`-R3).** The served
/// quad does not move for the **twenty-second** measurement: `IN1b` added no
/// served tool, no capability and no schema field, IN2 Part A adds one
/// **registry-only** capability, `propose_fix`, which `served_tools()`'s
/// `COMPACT_TOOL_NAMES` filter never publishes, IN2B Part B rewords two
/// registry-only texts, which the filter never publishes either, and MO1 A4a
/// adds two **registry-only** generated mutators, which the compact authority
/// never serves either, MO1 A4b adds three more of the same shape,
/// MO1 A4c adds the last one, MO1 Part C adds one **registry-only**
/// planner, `plan_motion`, MO2 Part A generates four more
/// **registry-only** mutators, and MO2 Part B adds one **registry-only**
/// inspector, `preview_solo`. The registry sextuple does move, to
/// `153 / 64 / 89` before IX1. IX1 adds two inspectors and adjusts the
/// relink description. The count and byte pins below include those changes.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc7_the_agent_surface_is_unchanged_by_this_slice() {
    let core = Core::for_test(Document::default()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    // The served surface, over the live endpoint.
    let tools = client.list_tools(None).await.unwrap().tools;
    assert_eq!(
        tools.len(),
        7,
        "no part of AU1, AU2, AU3, AU4, AU5, or AU6 adds a served tool"
    );
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        kinewright_agent::compact_tool_names()
    );

    let registry = kinewright_agent::capability_tool_names().unwrap();
    let operations = kinewright_agent::operation_tools().unwrap();
    assert_eq!(
        registry.len(),
        198,
        "AU1 adds set_track_mix and get_audio_levels; AU2 Part A adds no tool; \
         AU2 Part B adds set_audio_master, set_pan_law and get_audio_spectrum; \
         AU3 Part A adds get_audio_qc; AU3 Part B adds none; \
         AU4 Part A adds set_clip_gain_envelope and set_track_automation; \
         AU4 Part B adds plan_audio_ducking and plan_clip_fades; \
         AU5 Part A adds get_audio_repair; \
         AU5 Part B adds plan_dialogue_repair, capture_room_tone and plan_room_tone_fill; \
         AU6 §5.4 Part A and Part B add no capability at all; \
         IN1 Part A adds get_incidents and resolve_incident as internal capabilities; \
         MO1 A4a generates upsert_effect_keyframe and remove_effect_keyframe; \
         MO1 A4b generates set_effect_enabled, set_clip_enabled and set_clip_enabled_curve; \
         MO1 A4c generates copy_clip_attributes; \
         MO1 Part C adds plan_motion; \
         MO2 Part A generates set_clip_blend_mode, add_adjustment_clip, add_solid_clip and set_solid_color; \
         MO2 Part B adds preview_solo; IX1 adds two inspectors; \
         MO3 generates seven composite shot operations and adds get_composite_shot, followed by get_review_range, track_graphic and motion_track; \
         MO6 adds set_title_reveal_curve, set_title_animation, plan_graphic_copy, set_template_fields, list_graphics and plan_graphic; \
         angle switching adds plan_angle_cuts; \
         MO5 adds set_clip_track_matte; pasting adds plan_paste_clips; the project format adds set_project_format; JA-4 adds get_script_takes; layer parenting adds set_clip_parent; exporting with transparency adds queue_transparent_export; shapes add add_shape_clip and set_shape_kind; MO4 adds set_clip_time_remap, trim_remapped_clip and plan_speed_ramp; MO9 adds add_particle_clip. BL1 adds import_model, get_model_parts, get_model_cameras, plan_camera_match, add_model_clip, set_model_screen, set_model_camera, inspect_blender_scene, render_blender_still and render_blender_clip. Project decisions add get_project_decisions"
    );
    assert_eq!(
        operations.len(),
        85,
        "AU2 Part B generates two more mutators; neither part of AU3 generates one; \
         AU4 Part A generates two more; AU4 Part B generates none; \
         AU5 Part A generates none, because it adds no Operation variant; \
         AU5 Part B generates none either, because capture_room_tone submits an ordinary AddAsset; \
         AU6 adds no Operation variant; IN1 Part A adds none either; \
         MO1 A4a adds UpsertEffectKeyframe and RemoveEffectKeyframe; \
         MO1 A4b adds SetEffectEnabled, SetClipEnabled and SetClipEnabledCurve; \
         MO1 A4c adds CopyClipAttributes; \
         MO2 Part A adds SetClipBlendMode, AddAdjustmentClip, AddSolidClip and SetSolidColor; \
         MO3 adds the seven composite shot operations; MO6 adds SetTitleRevealCurve, SetTitleAnimation and SetTemplateFields; \
         MO5 adds SetClipTrackMatte; the project format adds SetProjectFormat; layer parenting adds SetClipParent; shapes add AddShapeClip and SetShapeKind; MO4 adds SetClipTimeRemap and TrimRemappedClip; MO9 adds AddParticleClip. BL1 adds AddModelClip, SetModelScreen and SetModelCamera"
    );
    for name in [
        "set_track_mix",
        "get_audio_levels",
        "set_audio_master",
        "set_pan_law",
        "get_audio_spectrum",
        "get_audio_qc",
        "set_clip_gain_envelope",
        "set_track_automation",
        "plan_audio_ducking",
        "plan_clip_fades",
        "get_audio_repair",
        "plan_dialogue_repair",
        "capture_room_tone",
        "plan_room_tone_fill",
        "plan_sound_cue",
    ] {
        assert!(registry.iter().any(|entry| entry == name), "missing {name}");
    }
    assert_eq!(
        registry.len() - operations.len(),
        113,
        "AU1 adds get_audio_levels; AU2 Part B adds get_audio_spectrum; \
         AU3 Part A adds get_audio_qc; AU3 Part B adds no inspector; \
         AU4 Part A adds no inspector; AU4 Part B adds the two planners; \
         AU5 Part A adds get_audio_repair; AU5 Part B adds all three of its capabilities; \
         AU6 §5.4 Part A and Part B add none; \
         IN1 Part A adds get_incidents and resolve_incident; \
         IN2 Part A adds propose_fix; \
         MO1 Part C adds plan_motion; MO2 Part B adds preview_solo; IX1 adds two inspectors; \
         MO3 adds get_composite_shot; angle switching adds plan_angle_cuts. BL1 adds import_model, get_model_parts, get_model_cameras, plan_camera_match, inspect_blender_scene, render_blender_still and render_blender_clip. Project decisions add get_project_decisions"
    );
    let spectrum = registry
        .iter()
        .position(|entry| entry == "get_audio_spectrum")
        .unwrap();
    assert_eq!(
        registry.get(spectrum + 1).map(String::as_str),
        Some("get_audio_qc"),
        "AU3 §4.2: get_audio_qc is registered directly after get_audio_spectrum"
    );
    let qc = registry
        .iter()
        .position(|entry| entry == "get_audio_qc")
        .unwrap();
    assert_eq!(
        registry.get(qc + 1).map(String::as_str),
        Some("get_audio_repair"),
        "AU5 §4.3: get_audio_repair is registered directly after get_audio_qc"
    );
    for (scalar, curve) in [
        ("set_track_mix", "set_track_automation"),
        ("set_clip_audio", "set_clip_gain_envelope"),
    ] {
        let index = registry.iter().position(|entry| entry == scalar).unwrap();
        assert_eq!(
            registry.get(index + 1).map(String::as_str),
            Some(curve),
            "AU4 §4.3: {curve} is registered directly after {scalar}"
        );
    }
    let normalization = registry
        .iter()
        .position(|entry| entry == "plan_audio_normalization")
        .unwrap();
    assert_eq!(
        registry.get(normalization - 1).map(String::as_str),
        Some("plan_audio_ducking"),
        "AU4 §6.3: plan_audio_ducking is registered directly before plan_audio_normalization"
    );
    assert_eq!(
        registry.get(normalization + 1).map(String::as_str),
        Some("plan_clip_fades"),
        "AU4 §6.3: plan_clip_fades is registered directly after plan_audio_normalization"
    );
    for (before, after) in [
        ("plan_dialogue_repair", "capture_room_tone"),
        ("capture_room_tone", "plan_room_tone_fill"),
    ] {
        let index = registry.iter().position(|entry| entry == before).unwrap();
        assert_eq!(
            registry.get(index + 1).map(String::as_str),
            Some(after),
            "AU5 §5.9: {after} is registered directly after {before}"
        );
    }
    for (before, after) in [
        ("plan_clip_fades", "plan_motion"),
        ("plan_motion", "preview_solo"),
        ("preview_solo", "plan_dialogue_repair"),
    ] {
        let index = registry.iter().position(|entry| entry == before).unwrap();
        assert_eq!(
            registry.get(index + 1).map(String::as_str),
            Some(after),
            "MO1 R20 / MO2 R24: {after} is registered directly after {before}"
        );
    }

    let metrics = server.tool_surface_metrics();
    assert_eq!(metrics.tool_count, 7);
    assert_eq!(metrics.serialized_bytes, 5_660, "{metrics:?}");
    assert_eq!(metrics.input_schema_bytes, 3_510, "{metrics:?}");
    assert_eq!(metrics.description_bytes, 998, "{metrics:?}");

    // MO2 R25/R30 (review 1 S1): the registry byte trio, so a registry-only
    // description or schema change cannot pass this pin site unseen.
    let registry_metrics = kinewright_agent::capability_tool_metrics().unwrap();
    assert_eq!(
        (
            registry_metrics.tool_count,
            registry_metrics.serialized_bytes,
            registry_metrics.input_schema_bytes,
            registry_metrics.description_bytes
        ),
        (198, 632_453, 434_151, 165_669),
        "registry={registry_metrics:?}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU1 §7 item 21: the generated `set_track_mix` mutator survives the whole
/// agent round trip — plan preparation, commit, and the compact state
/// rendering — and a neutral set removes both the entry and the suffix.
#[tokio::test(flavor = "multi_thread")]
async fn au1_set_track_mix_round_trips_through_edit_plans_and_state() {
    let core = Core::for_test(edit_plan_document()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let prepared = prepare_plan(
        &client,
        0,
        json!([{
            "op": "set_track_mix",
            "track": 1,
            "gain_tenth_db": -60,
            "pan_percent": 25,
            "mute": false,
            "solo": true
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let document = query_document(&core);
    assert_eq!(document.audio_mix.tracks.len(), 1);
    assert_eq!(document.track_mix(TrackId(1)).gain_tenth_db, -60);
    assert_eq!(document.track_mix(TrackId(1)).pan_percent, 25);
    assert!(document.track_mix(TrackId(1)).solo);

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    assert!(
        text.contains(
            "track 1 video sync_lock=true clips=1 mix=gain:-60,pan:25,mute:false,solo:true"
        ),
        "{text}"
    );

    // A neutral set removes the entry, so the suffix disappears again.
    let prepared = prepare_plan(
        &client,
        1,
        json!([{
            "op": "set_track_mix",
            "track": 1,
            "gain_tenth_db": 0,
            "pan_percent": 0,
            "mute": false,
            "solo": false
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    assert!(query_document(&core).audio_mix.tracks.is_empty());

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    assert!(
        text.contains("track 1 video sync_lock=true clips=1\n"),
        "{text}"
    );
    assert!(!text.contains("mix=gain:"), "{text}");

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU1 §7 item 21: `get_audio_levels` measured end to end on generated 440 Hz
/// sine media.
///
/// This test deliberately exercises `Analysis::mix_levels` on the REAL
/// `FfmpegMediaEngine` — no stub, no double — so it is the agent-side proof
/// that the measurement reaches the media engine's track stage. The engine
/// implements the facet in `engine.rs` by delegating to
/// `export::measure_mix_levels`; a `NotImplemented` failure on the first
/// assertion means that impl was lost, not that the measurement is a stub.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au1_get_audio_levels_measures_the_real_mix() {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30000/1001",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-frames:v",
        "60",
        "-t",
        "2.002",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    arguments.extend(["-c:a", "aac", "-shortest"]);
    let generated = GeneratedMedia::ffmpeg("au1-levels", &arguments, "mp4");
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();

    let mut document = single_clip_document(asset.clone());
    document.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Audio,
        name: None,
        sync_lock: true,
        clips: vec![Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(2),
            asset: asset.id,
            source_range: TimeCode::ZERO..asset.duration,
            content: kinewright_core::ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        }],
    });
    let duration = document.duration.0;
    assert!(
        duration > 2,
        "the fixture needs a measurable span: {duration}"
    );
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let baseline = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(
        baseline.is_error,
        Some(false),
        "get_audio_levels must measure the real mix: {baseline:?}"
    );
    let report = &baseline
        .structured_content
        .as_ref()
        .expect("get_audio_levels must publish the machine-readable report")["report"];
    assert_eq!(report["tracks"].as_array().unwrap().len(), 2);
    assert_eq!(report["any_solo"], false);
    let before = report["tracks"][0]["levels"]["integrated_lufs_hundredths"]
        .as_i64()
        .expect("the unmuted sine track must measure a programme loudness");
    assert!(
        report["tracks"][1]["levels"]["integrated_lufs_hundredths"].is_i64(),
        "{report}"
    );

    // -60 tenth-dB is -6 dB, so the track stem must fall by 600 hundredths.
    let prepared = prepare_plan(
        &client,
        0,
        json!([{
            "op": "set_track_mix",
            "track": 1,
            "gain_tenth_db": -60,
            "pan_percent": 0,
            "mute": false,
            "solo": false
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let attenuated = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(attenuated.is_error, Some(false), "{attenuated:?}");
    let report = &attenuated.structured_content.as_ref().unwrap()["report"];
    let after = report["tracks"][0]["levels"]["integrated_lufs_hundredths"]
        .as_i64()
        .expect("an attenuated sine is still not silent");
    assert!(
        (after - before + 600).abs() <= 5,
        "a -60 tenth-dB track gain must move the stem by -600 LUFS hundredths, \
         measured {before} -> {after}"
    );

    // A muted track reads null: its post-stage stem is exact silence.
    let prepared = prepare_plan(
        &client,
        1,
        json!([{
            "op": "set_track_mix",
            "track": 2,
            "gain_tenth_db": 0,
            "pan_percent": 0,
            "mute": true,
            "solo": false
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let muted = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(muted.is_error, Some(false), "{muted:?}");
    let report = &muted.structured_content.as_ref().unwrap()["report"];
    assert_eq!(report["tracks"][1]["mix"]["mute"], true);
    assert_eq!(report["tracks"][1]["audible"], false);
    assert!(
        report["tracks"][1]["levels"]["integrated_lufs_hundredths"].is_null(),
        "a muted track must read none: {report}"
    );
    let text = &muted.content[0].as_text().unwrap().text;
    assert!(
        text.contains("mute=true") && text.contains("lufs=none"),
        "{text}"
    );

    // An inverted range is refused rather than clamped.
    let inverted = invoke_capability(
        &client,
        "get_audio_levels",
        json!({"start_frame": 30, "end_frame": 10}),
    )
    .await;
    assert_eq!(inverted.is_error, Some(true), "{inverted:?}");

    let from_start = invoke_capability(
        &client,
        "get_audio_levels",
        json!({"start_frame": duration / 2}),
    )
    .await;
    assert_eq!(from_start.is_error, Some(false), "{from_start:?}");
    let range = &from_start.structured_content.as_ref().unwrap()["report"]["range"];
    assert_eq!(range["start"], json!(duration / 2), "{range}");
    assert_eq!(range["end"], json!(duration), "{range}");

    let to_end = invoke_capability(
        &client,
        "get_audio_levels",
        json!({"end_frame": duration / 2}),
    )
    .await;
    assert_eq!(to_end.is_error, Some(false), "{to_end:?}");
    let range = &to_end.structured_content.as_ref().unwrap()["report"]["range"];
    assert_eq!(range["start"], json!(0), "{range}");
    assert_eq!(range["end"], json!(duration / 2), "{range}");

    let beyond = invoke_capability(
        &client,
        "get_audio_levels",
        json!({"start_frame": 0, "end_frame": duration + 100_000}),
    )
    .await;
    assert_eq!(beyond.is_error, Some(false), "{beyond:?}");
    let report = &beyond.structured_content.as_ref().unwrap()["report"];
    assert_eq!(report["range"]["start"], json!(0), "{report}");
    assert_eq!(report["range"]["end"], json!(duration), "{report}");
    let text = &beyond.content[0].as_text().unwrap().text;
    assert!(
        text.contains(&format!("mix_levels range=0..{duration} ")),
        "{text}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU2 §7 item B17: the two Part B mutators survive the whole agent round
/// trip — plan preparation, commit, and the compact state rendering — beside
/// a bus carrying the new fader, and a neutral set removes every line again.
///
/// The AU1 sibling above is
/// `au1_set_track_mix_round_trips_through_edit_plans_and_state`; this test
/// mirrors its shape.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au2_set_audio_master_and_pan_law_round_trip_through_edit_plans_and_state() {
    let core = Core::for_test(edit_plan_document()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let prepared = prepare_plan(
        &client,
        0,
        json!([
            {
                "op": "upsert_audio_bus",
                "bus": {
                    "id": 1,
                    "name": "Dialogue",
                    "tracks": [1],
                    "gain_tenth_db": -35
                }
            },
            {
                "op": "set_audio_master",
                "master": {
                    "gain_tenth_db": 15,
                    "effects": [{
                        "id": 9,
                        "name": "audio_true_peak_limiter",
                        "parameters": {"ceiling_tenth_db": -10}
                    }]
                }
            },
            {"op": "set_pan_law", "law": "constant_power"}
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let document = query_document(&core);
    assert_eq!(document.audio_mix.master.gain_tenth_db, 15);
    assert_eq!(document.audio_mix.master.effects.len(), 1);
    assert!(!document.audio_mix.master.is_neutral());
    assert_eq!(
        document.audio_mix.pan_law,
        kinewright_core::PanLaw::ConstantPower
    );
    assert_eq!(
        document
            .audio_mix
            .bus(kinewright_core::AudioBusId(1))
            .expect("the bus must be stored")
            .gain_tenth_db,
        -35
    );

    // AU2 §6.3: the pan law first, then the buses, then the master.
    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    assert!(
        text.contains(
            "audio_pan_law=constant_power\naudio_buses:\n  audio_bus 1 \"Dialogue\" tracks=1 gain=-35 sidechain=none effects=none\naudio_master gain=15 effects=[9:audio_true_peak_limiter(ceiling_tenth_db=-10)]"
        ),
        "{text}"
    );

    let prepared = prepare_plan(
        &client,
        1,
        json!([
            {"op": "set_audio_master", "master": {"gain_tenth_db": 0, "effects": []}},
            {"op": "set_pan_law", "law": "balance"},
            {
                "op": "upsert_audio_bus",
                "bus": {"id": 1, "name": "Dialogue", "tracks": [1], "gain_tenth_db": 0}
            }
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let document = query_document(&core);
    assert!(document.audio_mix.master.is_neutral());
    assert!(document.audio_mix.pan_law.is_balance());

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    assert!(
        text.contains("  audio_bus 1 \"Dialogue\" tracks=1 sidechain=none effects=none"),
        "{text}"
    );
    assert!(!text.contains("audio_pan_law"), "{text}");
    assert!(!text.contains("audio_master"), "{text}");
    assert!(!text.contains("gain="), "{text}");

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU4 §4.1: one rendered `[at:value:Interp,...]` list turned back into the
/// JSON curve a mutator takes, so a test can prove the agent can read a curve
/// out of `get_timeline_state` and write it straight back (rule 34).
fn curve_from_rendered(rendered: &str) -> serde_json::Value {
    let keyframes = rendered
        .split(',')
        .map(|keyframe| {
            let mut fields = keyframe.split(':');
            let at: i64 = fields.next().unwrap().parse().unwrap();
            let value: i64 = fields.next().unwrap().parse().unwrap();
            let interpolation = fields.next().unwrap();
            assert!(fields.next().is_none(), "{keyframe} has a fourth field");
            json!({
                "at": at,
                "value": value,
                "interpolation": pascal_to_snake(interpolation)
            })
        })
        .collect::<Vec<_>>();
    json!({"keyframes": keyframes})
}

/// `EaseInOut` -> `ease_in_out`: the rendering prints the `Debug` name and the
/// wire takes serde's `snake_case` one.
fn pascal_to_snake(value: &str) -> String {
    let mut snake = String::new();
    for (index, character) in value.char_indices() {
        if character.is_uppercase() && index != 0 {
            snake.push('_');
        }
        snake.extend(character.to_lowercase());
    }
    snake
}

/// The `[...]` payload of one rendered curve field, by its key.
fn rendered_curve(text: &str, key: &str) -> String {
    let start = text
        .find(key)
        .unwrap_or_else(|| panic!("{key} must be rendered: {text}"))
        + key.len();
    let end = start
        + text[start..]
            .find(']')
            .expect("every rendered curve closes its bracket");
    text[start..end].to_owned()
}

/// AU4 §7 item A17: the two new curve mutators survive the whole agent round
/// trip — plan preparation, commit, the compact state rendering, and the
/// clear — on the AU1/AU2 template
/// (`au1_set_track_mix_round_trips_through_edit_plans_and_state`,
/// `au2_set_audio_master_and_pan_law_round_trip_through_edit_plans_and_state`).
///
/// The two refusals at the end are the wire half of AU4 §0 E1 and of rule 39:
/// an omitted `curve` is an error rather than a silent clear, and an unknown
/// `parameter` gets the closed vocabulary back.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au4_set_clip_gain_envelope_and_track_automation_round_trip_through_edit_plans_and_state() {
    let core = Core::for_test(edit_plan_document()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let prepared = prepare_plan(
        &client,
        0,
        json!([
            {
                "op": "set_clip_gain_envelope",
                "clip": 1,
                "curve": {"keyframes": [
                    {"at": 0, "value": 0, "interpolation": "linear"},
                    {"at": 30, "value": -60, "interpolation": "hold"},
                    {"at": 59, "value": -120, "interpolation": "ease_in_out"}
                ]}
            },
            {
                "op": "set_track_automation",
                "track": 1,
                "parameter": "gain_tenth_db",
                "curve": {"keyframes": [
                    {"at": 0, "value": 0, "interpolation": "linear"},
                    {"at": 45, "value": -45, "interpolation": "hold"}
                ]}
            },
            {
                "op": "set_track_automation",
                "track": 1,
                "parameter": "pan_percent",
                "curve": {"keyframes": [
                    {"at": 0, "value": -100, "interpolation": "ease_in"},
                    {"at": 59, "value": 100, "interpolation": "linear"}
                ]}
            }
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let document = query_document(&core);
    let clip = &document.tracks[0].clips[0];
    assert_eq!(
        clip.audio_gain_curve
            .as_ref()
            .expect("the envelope must be stored")
            .keyframes
            .len(),
        3
    );
    assert_eq!(document.audio_mix.tracks.len(), 1);
    let mix = document.track_mix(TrackId(1));
    assert_eq!(mix.gain_tenth_db, 0);
    assert_eq!(mix.pan_percent, 0);
    assert!(mix.gain_curve.is_some() && mix.pan_curve.is_some());
    assert!(!mix.is_neutral());

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    assert!(
        text.contains(
            "track 1 video sync_lock=true clips=1 mix=gain:0,pan:0,mute:false,solo:false,gain_curve:[0:0:Linear,45:-45:Hold],pan_curve:[0:-100:EaseIn,59:100:Linear]\n"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            " audio=gain:0,fade_in:0f,fade_out:0f,envelope:[0:0:Linear,30:-60:Hold,59:-120:EaseInOut]"
        ),
        "{text}"
    );

    let prepared = prepare_plan(
        &client,
        1,
        json!([
            {"op": "set_clip_gain_envelope", "clip": 1, "curve": null},
            {"op": "set_track_automation", "track": 1, "parameter": "gain_tenth_db", "curve": null},
            {"op": "set_track_automation", "track": 1, "parameter": "pan_percent", "curve": null}
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let cleared = query_document(&core);
    assert!(cleared.tracks[0].clips[0].audio_gain_curve.is_none());
    assert!(cleared.audio_mix.tracks.is_empty());
    assert_eq!(
        serde_json::to_string(&cleared).unwrap(),
        serde_json::to_string(&edit_plan_document()).unwrap(),
        "clearing the last curve must leave the document byte-identical to one that never had one"
    );

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    assert!(
        text.contains("track 1 video sync_lock=true clips=1\n"),
        "{text}"
    );
    for absent in [
        "mix=gain:",
        "envelope:",
        "gain_curve",
        "pan_curve",
        " audio=",
    ] {
        assert!(!text.contains(absent), "{absent} in {text}");
    }

    // AU4 §0 E1: an omitted `curve` is an error, never a silent clear.
    let omitted = prepare_plan(
        &client,
        2,
        json!([{"op": "set_clip_gain_envelope", "clip": 1}]),
    )
    .await;
    assert_eq!(omitted.is_error, Some(true), "{omitted:?}");
    let text = &omitted.content[0].as_text().unwrap().text;
    assert!(text.contains("missing field `curve`"), "{text}");
    let omitted = prepare_plan(
        &client,
        2,
        json!([{"op": "set_track_automation", "track": 1, "parameter": "gain_tenth_db"}]),
    )
    .await;
    assert_eq!(omitted.is_error, Some(true), "{omitted:?}");
    let text = &omitted.content[0].as_text().unwrap().text;
    assert!(text.contains("missing field `curve`"), "{text}");

    let unknown = prepare_plan(
        &client,
        2,
        json!([{
            "op": "set_track_automation",
            "track": 1,
            "parameter": "loudness",
            "curve": {"keyframes": [{"at": 0, "value": 0, "interpolation": "linear"}]}
        }]),
    )
    .await;
    assert_eq!(unknown.is_error, Some(true), "{unknown:?}");
    let text = &unknown.content[0].as_text().unwrap().text;
    assert!(
        text.contains("unknown track automation parameter")
            && text.contains("gain_tenth_db")
            && text.contains("pan_percent"),
        "{text}"
    );
    // Nothing was applied by any refusal.
    assert_eq!(
        serde_json::to_string(&query_document(&core)).unwrap(),
        serde_json::to_string(&edit_plan_document()).unwrap()
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU4 §7 item A17, rule 34: whole-owner-set semantics on `upsert_audio_bus`
/// and `set_audio_master`, made recoverable by the `render_*` spelling.
///
/// A curve-bearing bus round-trips: the fader ride read out of
/// `get_timeline_state` is written straight back and the document does not
/// move a byte. Then the same call with `gain_curve` **omitted** clears it,
/// exactly as an omitted `effects` clears the chain — which is the reason the
/// rendering has to carry the curve in the first place.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au4_audio_bus_and_master_fader_curves_round_trip_and_clear_when_omitted() {
    let core = Core::for_test(edit_plan_document()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let prepared = prepare_plan(
        &client,
        0,
        json!([
            {
                "op": "upsert_audio_bus",
                "bus": {
                    "id": 1,
                    "name": "Dialogue",
                    "tracks": [1],
                    "gain_tenth_db": -35,
                    "gain_curve": {"keyframes": [
                        {"at": 0, "value": -35, "interpolation": "linear"},
                        {"at": 30, "value": 0, "interpolation": "ease_out"}
                    ]}
                }
            },
            {
                "op": "set_audio_master",
                "master": {
                    "gain_tenth_db": 15,
                    "gain_curve": {"keyframes": [{"at": 0, "value": 15, "interpolation": "hold"}]}
                }
            }
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = state.content[0].as_text().unwrap().text.clone();
    assert!(
        text.contains(
            "  audio_bus 1 \"Dialogue\" tracks=1 gain=-35 gain_curve=[0:-35:Linear,30:0:EaseOut] sidechain=none effects=none\naudio_master gain=15 gain_curve=[0:15:Hold] effects=none"
        ),
        "{text}"
    );

    let before = query_document(&core);
    let bus_curve = curve_from_rendered(&rendered_curve(&text, "gain_curve=["));
    let prepared = prepare_plan(
        &client,
        1,
        json!([{
            "op": "upsert_audio_bus",
            "bus": {
                "id": 1,
                "name": "Dialogue",
                "tracks": [1],
                "gain_tenth_db": -35,
                "gain_curve": bus_curve
            }
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    assert_eq!(
        serde_json::to_string(&query_document(&core)).unwrap(),
        serde_json::to_string(&before).unwrap(),
        "writing back the rendered fader curve must be the identity"
    );

    let prepared = prepare_plan(
        &client,
        2,
        json!([
            {
                "op": "upsert_audio_bus",
                "bus": {"id": 1, "name": "Dialogue", "tracks": [1], "gain_tenth_db": -35}
            },
            {"op": "set_audio_master", "master": {"gain_tenth_db": 15}}
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(2, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let document = query_document(&core);
    assert!(
        document
            .audio_mix
            .bus(kinewright_core::AudioBusId(1))
            .expect("the bus survives the clear")
            .gain_curve
            .is_none(),
        "an omitted gain_curve must clear the bus fader ride"
    );
    assert!(
        document.audio_mix.master.gain_curve.is_none(),
        "an omitted gain_curve must clear the master fader ride"
    );

    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let text = &state.content[0].as_text().unwrap().text;
    assert!(
        text.contains(
            "  audio_bus 1 \"Dialogue\" tracks=1 gain=-35 sidechain=none effects=none\naudio_master gain=15 effects=none"
        ),
        "{text}"
    );
    assert!(!text.contains("gain_curve"), "{text}");

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU4 §7 item A18: `get_audio_levels`' golden pair.
///
/// `measure_mix_levels` puts `document.track_mix(track.id)` straight into
/// `TrackLevels.mix`, so the two new `Option` fields reach the agent's
/// structured content automatically. They are default-omitted, so a curve-free
/// report carries neither key — which is why the AU1 golden
/// (`au1_get_audio_levels_measures_the_real_mix`) is byte-unchanged — and a
/// curve-bearing one carries both, with every leaf still an integer, boolean,
/// string or null.
///
/// The measurement runs on the real `FfmpegMediaEngine`, but this test asserts
/// the report's *shape*, not the audible effect of the ride: how automation
/// changes the measured stem is AU4 §3's media evidence (A10-A12), not the
/// agent's.
#[tokio::test(flavor = "multi_thread")]
async fn au4_get_audio_levels_reports_both_track_automation_curves() {
    let generated = au3_sine_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let document = single_clip_document(asset);
    let duration = document.duration.0;
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    // Without a curve: neither key appears anywhere in the report.
    let baseline = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(baseline.is_error, Some(false), "{baseline:?}");
    let report = baseline
        .structured_content
        .as_ref()
        .expect("get_audio_levels must publish the machine-readable report")["report"]
        .clone();
    let serialized = serde_json::to_string(&report).unwrap();
    for absent in ["gain_curve", "pan_curve"] {
        assert!(
            !serialized.contains(absent),
            "an absent curve must be omitted: {serialized}"
        );
    }
    assert_integer_leaves("report", &report);
    let baseline_mix = report["tracks"][0]["mix"].clone();

    let prepared = prepare_plan(
        &client,
        0,
        json!([
            {
                "op": "set_track_automation",
                "track": 1,
                "parameter": "gain_tenth_db",
                "curve": {"keyframes": [
                    {"at": 0, "value": 0, "interpolation": "linear"},
                    {"at": duration - 1, "value": -60, "interpolation": "linear"}
                ]}
            },
            {
                "op": "set_track_automation",
                "track": 1,
                "parameter": "pan_percent",
                "curve": {"keyframes": [{"at": 0, "value": -50, "interpolation": "hold"}]}
            }
        ]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let automated = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(automated.is_error, Some(false), "{automated:?}");
    let report = automated.structured_content.as_ref().unwrap()["report"].clone();
    let mix = &report["tracks"][0]["mix"];
    assert_eq!(
        mix["gain_curve"]["keyframes"],
        json!([
            {"at": 0, "value": 0, "interpolation": "linear"},
            {"at": duration - 1, "value": -60, "interpolation": "linear"}
        ]),
        "{report}"
    );
    assert_eq!(
        mix["pan_curve"]["keyframes"],
        json!([{"at": 0, "value": -50, "interpolation": "hold"}]),
        "{report}"
    );
    assert_integer_leaves("report", &report);

    let mut stripped = mix.clone();
    let stripped = stripped.as_object_mut().unwrap();
    stripped.remove("gain_curve");
    stripped.remove("pan_curve");
    assert_eq!(
        serde_json::to_string(&serde_json::Value::Object(stripped.clone())).unwrap(),
        serde_json::to_string(&baseline_mix).unwrap(),
        "the two Option fields are the only change AU4 makes to TrackLevels.mix"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// One band's measured level, in hundredths of a dBFS, from a structured
/// `get_audio_spectrum` report. Panics on a silent band, which none of the
/// 1 kHz fixture's measured points has.
fn spectrum_band_level(report: &serde_json::Value, center_hertz_tenths: i64) -> i64 {
    report["bands"]
        .as_array()
        .expect("every report carries its bands")
        .iter()
        .find(|band| band["center_hertz_tenths"] == json!(center_hertz_tenths))
        .unwrap_or_else(|| panic!("band {center_hertz_tenths} must be reported: {report}"))
        ["level_dbfs_hundredths"]
        .as_i64()
        .unwrap_or_else(|| panic!("band {center_hertz_tenths} measured silent: {report}"))
}

/// AU2 §7 item B17: `get_audio_spectrum` measured end to end on generated
/// 1 kHz sine media.
///
/// Like its AU1 sibling `au1_get_audio_levels_measures_the_real_mix`, this
/// test deliberately exercises `Analysis::mix_spectrum` on the REAL
/// `FfmpegMediaEngine` — no stub, no double — so it is the agent-side proof
/// that the measurement reaches the media engine's mix path. The engine
/// implements the facet in `engine.rs` by delegating to
/// `export::measure_mix_spectrum`; a `NotImplemented` failure on the first
/// assertion means that impl was lost, not that the measurement is a stub.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au2_get_audio_spectrum_measures_the_real_mix() {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30000/1001",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=1000:sample_rate=48000",
        "-frames:v",
        "60",
        "-t",
        "2.002",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    arguments.extend(["-c:a", "aac", "-shortest"]);
    let generated = GeneratedMedia::ffmpeg("au2-spectrum", &arguments, "mp4");
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let document = single_clip_document(asset);
    let duration = document.duration.0;
    assert!(
        duration > 30,
        "the fixture must exceed the 512 ms Welch minimum: {duration}"
    );
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    // AU2 §6.2: omitting both bounds measures the whole timeline at master.
    let master = invoke_capability(&client, "get_audio_spectrum", json!({})).await;
    assert_eq!(
        master.is_error,
        Some(false),
        "get_audio_spectrum must measure the real mix: {master:?}"
    );
    let structured = master
        .structured_content
        .as_ref()
        .expect("get_audio_spectrum must publish the machine-readable report");
    assert_eq!(structured["timeline_revision"], json!(0));
    let report = &structured["report"];
    assert_eq!(report["point"], json!("master"), "{report}");
    assert_eq!(report["range"]["start"], json!(0), "{report}");
    assert_eq!(report["range"]["end"], json!(duration), "{report}");
    assert_eq!(report["sample_rate"], json!(48_000), "{report}");
    assert!(
        report["segments"].as_u64().unwrap() >= 2,
        "Welch needs at least two segments: {report}"
    );

    let bands = report["bands"].as_array().unwrap();
    assert_eq!(bands.len(), 31, "31 ISO third-octave bands: {report}");
    assert_eq!(bands[0]["center_hertz_tenths"], json!(200));
    assert_eq!(bands[30]["center_hertz_tenths"], json!(200_000));
    let peak = bands
        .iter()
        .max_by_key(|band| band["level_dbfs_hundredths"].as_i64().unwrap_or(i64::MIN))
        .unwrap();
    assert_eq!(
        peak["center_hertz_tenths"],
        json!(10_000),
        "a 1 kHz sine must peak in the 1000 Hz band: {report}"
    );

    let text = &master.content[0].as_text().unwrap().text;
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines.len(), 32, "one header and 31 band lines: {text}");
    assert!(
        lines[0].starts_with(&format!(
            "mix_spectrum range=0..{duration} point=master sample_frames="
        )) && lines[0].ends_with("levels in dBFS hundredths"),
        "{text}"
    );
    for (index, centre) in ["20", "25", "31.5", "40", "50"].into_iter().enumerate() {
        assert!(
            lines[index + 1].starts_with(&format!("band {centre} "))
                && lines[index + 1].ends_with(" window_limited"),
            "{text}"
        );
    }
    assert!(lines[6].starts_with("band 63 "), "{text}");
    assert!(!lines[6].ends_with(" window_limited"), "{text}");
    assert!(lines[31].starts_with("band 20000 "), "{text}");
    assert!(!text.ends_with('\n'), "{text}");

    // A track target and a bus target, both through the real mix path.
    let track = invoke_capability(&client, "get_audio_spectrum", json!({"track": 1})).await;
    assert_eq!(track.is_error, Some(false), "{track:?}");
    let report = &track.structured_content.as_ref().unwrap()["report"];
    assert_eq!(report["point"], json!({"track": 1}), "{report}");
    let peak = report["bands"]
        .as_array()
        .unwrap()
        .iter()
        .max_by_key(|band| band["level_dbfs_hundredths"].as_i64().unwrap_or(i64::MIN))
        .unwrap()
        .clone();
    assert_eq!(peak["center_hertz_tenths"], json!(10_000), "{report}");
    let track_1k = spectrum_band_level(report, 10_000);
    assert!(
        track.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("point=track 1"),
        "{track:?}"
    );

    let prepared = prepare_plan(
        &client,
        0,
        json!([{
            "op": "upsert_audio_bus",
            "bus": {"id": 1, "name": "Dialogue", "tracks": [1], "gain_tenth_db": -60}
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");

    let bus = invoke_capability(&client, "get_audio_spectrum", json!({"bus": 1})).await;
    assert_eq!(bus.is_error, Some(false), "{bus:?}");
    let report = &bus.structured_content.as_ref().unwrap()["report"];
    assert_eq!(report["point"], json!({"bus": 1}), "{report}");
    let peak = report["bands"]
        .as_array()
        .unwrap()
        .iter()
        .max_by_key(|band| band["level_dbfs_hundredths"].as_i64().unwrap_or(i64::MIN))
        .unwrap()
        .clone();
    assert_eq!(peak["center_hertz_tenths"], json!(10_000), "{report}");
    let bus_1k = spectrum_band_level(report, 10_000);
    assert!(
        (bus_1k - track_1k + 600).abs() <= 5,
        "a -60 tenth-dB bus gain must move the 1 kHz band by -600 hundredths, \
         measured track {track_1k} -> bus {bus_1k}"
    );
    assert!(
        bus.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("point=bus 1"),
        "{bus:?}"
    );

    let short = invoke_capability(
        &client,
        "get_audio_spectrum",
        json!({"start_frame": 0, "end_frame": 10}),
    )
    .await;
    assert_eq!(short.is_error, Some(true), "{short:?}");
    let text = &short.content[0].as_text().unwrap().text;
    assert!(
        text.contains("could not measure the mix spectrum")
            && text.contains("mix spectrum needs at least 24576 sample frames"),
        "{text}"
    );

    let inverted = invoke_capability(
        &client,
        "get_audio_spectrum",
        json!({"start_frame": 30, "end_frame": 10}),
    )
    .await;
    assert_eq!(inverted.is_error, Some(true), "{inverted:?}");
    assert!(
        inverted.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("get_audio_spectrum needs start_frame < end_frame; got 30..10"),
        "{inverted:?}"
    );

    // Two targets at once is a caller error, not a silent preference.
    let both =
        invoke_capability(&client, "get_audio_spectrum", json!({"track": 1, "bus": 1})).await;
    assert_eq!(both.is_error, Some(true), "{both:?}");
    assert_eq!(
        both.content[0].as_text().unwrap().text,
        "get_audio_spectrum takes at most one of track and bus"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU3: one managed clip carrying a 440 Hz sine at lavfi's default amplitude
/// (1/8 full scale, about -18 dBFS), 60 frames at exactly 30 fps so one
/// project frame is exactly 1 600 sample frames at 48 kHz and the whole
/// 2 s programme is 96 000. The AU1/AU2 fixture pattern with an integer rate.
fn au3_sine_media() -> GeneratedMedia {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-frames:v",
        "60",
        "-t",
        "2.002",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    arguments.extend(["-c:a", "aac", "-shortest"]);
    GeneratedMedia::ffmpeg("au3-audio-qc", &arguments, "mp4")
}

/// AU3: `au3_sine_media`'s 440 Hz sine at -20 dBFS with a hot 0.5 ms 2 kHz
/// tick at 0.9 full scale every 100 ms on top, so the delivery limiter has
/// something to do. Same container, rate, and 60-frame length as its sibling,
/// which keeps the QC pins on `au3_sine_media` untouched.
///
/// Making the sine *louder* would not do it. Loudness normalization is
/// level-independent: the planner asks for `target - measured_lufs` dB of
/// gain, so the peak arriving at the limiter is
/// `source_peak - source_lufs + target` — the source's peak-to-loudness ratio
/// plus the target, whatever the file's absolute level. A steady sine's PLR is
/// about 5.7 dB, so at -1600 its normalized peak sits roughly 13 dB under the
/// -300 processing ceiling however hot the file is, and `volume=12dB` only
/// drives the plan to a *negative* gain, leaving the limiter idler still.
/// Crest is what engages it, and the tick is what supplies crest: the file
/// measures about -0.4 dBTP against -21.4 LUFS, a PLR near 21 dB (about 18 dB
/// once the mono clip is panned into the stereo mix), which puts the
/// normalized peak over the ceiling.
///
/// The split of duties is deliberate. The steady tone carries the loudness, so
/// the four-iteration convergence loop still lands inside the tolerance (it
/// stops at -1660, 40 hundredths inside the requested +/-100); the
/// tick carries the peak, and at 0.5 ms it is far shorter than the emitted
/// compressor's 5 ms attack, so the compressor cannot swallow it and the
/// true-peak limiter is what holds the ceiling. A denser or louder tick makes
/// the tick itself carry the programme loudness, and then limiting it costs
/// more loudness than the loop can win back: at 5 ms bursts every 100 ms with
/// no tone the plan lands at -1687, and at 2 ms bursts it fails outright with
/// "normalization could not satisfy the delivery contract".
fn au3_hot_sine_media() -> GeneratedMedia {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30",
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=0.10*sin(2*PI*440*t)+0.9*sin(2*PI*2000*t)*lt(mod(t\\,0.1)\\,0.0005):s=48000",
        "-frames:v",
        "60",
        "-t",
        "2.002",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    arguments.extend(["-c:a", "aac", "-shortest"]);
    GeneratedMedia::ffmpeg("au3-audio-hot", &arguments, "mp4")
}

/// CC6's walk over the QC report, applied to the whole `get_audio_qc`
/// envelope: every leaf is an integer, a bool, a string, or null (AU3 A14).
fn assert_integer_leaves(path: &str, value: &serde_json::Value) {
    match value {
        serde_json::Value::Number(number) => assert!(
            number.is_i64() || number.is_u64(),
            "{path} = {number} is not an integer"
        ),
        serde_json::Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                assert_integer_leaves(&format!("{path}[{index}]"), item);
            }
        }
        serde_json::Value::Object(map) => {
            for (key, item) in map {
                assert_integer_leaves(&format!("{path}.{key}"), item);
            }
        }
        serde_json::Value::Null | serde_json::Value::Bool(_) | serde_json::Value::String(_) => {}
    }
}

/// AU3 §7 items A14 and A15: `get_audio_qc` is integer-reported and
/// evidence-only over the live endpoint.
///
/// The closed argument schema, the stale-revision envelope, the inverted-range
/// refusal, and `get_delivery_profiles`' published targets need no decoder
/// and come first; the sub-block refusal text, the four text lines, the
/// all-integer envelope, and the profile-bound report are measured on the
/// real 440 Hz fixture. Nothing on this path moves the revision.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au3_get_audio_qc_is_evidence_only_and_revision_gated() {
    let generated = au3_sine_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let document = single_clip_document(asset);
    let duration = document.duration.0;
    assert_eq!(duration, 60, "the fixture is exactly 60 frames at 30 fps");
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let before = query_document(&core);
    let revision = invoke_capability(&client, "get_color_context", json!({}))
        .await
        .structured_content
        .as_ref()
        .unwrap()["timeline_revision"]
        .as_u64()
        .unwrap();

    let opened = client
        .call_tool(
            CallToolRequestParams::new("get_capability")
                .with_arguments(json!({"name": "get_audio_qc"}).as_object().unwrap().clone()),
        )
        .await
        .unwrap();
    assert_eq!(opened.is_error, Some(false));
    let opened = opened.structured_content.as_ref().unwrap();
    assert_eq!(opened["capability"]["kind"], "inspector");
    let properties = opened["input_schema"]["properties"].as_object().unwrap();
    for present in ["expected_revision", "start_frame", "end_frame", "profile"] {
        assert!(properties.contains_key(present), "missing {present}");
    }
    assert_eq!(properties.len(), 4, "{opened}");
    assert_eq!(opened["input_schema"]["additionalProperties"], json!(false));
    let summary = opened["capability"]["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("Measure evidence-only audio QC of the master mix")
            && summary.ends_with("every value an integer in hundredths."),
        "{summary}"
    );

    // A stale revision is the uniform envelope, refused before any decode.
    let stale = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"expected_revision": revision + 7}),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));
    let stale_body = stale.structured_content.as_ref().unwrap();
    assert_eq!(stale_body["code"], "stale_revision");
    assert_eq!(stale_body["applied"], false);
    assert_eq!(stale_body["evidence_only"], true);
    assert_eq!(stale_body["details"]["expected_revision"], revision + 7);
    assert_eq!(stale_body["details"]["actual_revision"], revision);

    // An inverted range is refused rather than clamped.
    let inverted = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"start_frame": 30, "end_frame": 10}),
    )
    .await;
    assert_eq!(inverted.is_error, Some(true));
    assert_eq!(
        inverted.content[0].as_text().unwrap().text,
        "get_audio_qc needs start_frame < end_frame; got 30..10"
    );

    let unknown = client
        .call_tool(
            CallToolRequestParams::new("invoke_capability").with_arguments(
                json!({"name": "get_audio_qc", "arguments": {"resolution": "proxy"}})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await;
    assert!(unknown.is_err(), "{unknown:?}");

    let profiles = invoke_capability(&client, "get_delivery_profiles", json!({})).await;
    assert_eq!(profiles.is_error, Some(false), "{profiles:?}");
    let profiles = profiles.structured_content.as_ref().unwrap()["profiles"]
        .as_array()
        .unwrap()
        .clone();
    assert_eq!(profiles.len(), 4);
    for profile in &profiles {
        let expected = match profile["id"].as_str().unwrap() {
            "source_master" => -2_300,
            "youtube_1080p" | "vertical_short" | "square_social" => -1_400,
            other => panic!("unexpected profile {other}"),
        };
        let target = &profile["loudness_target"];
        assert_eq!(target["integrated_lufs_hundredths"], expected, "{profile}");
        assert_eq!(target["tolerance_lu_hundredths"], 100, "{profile}");
        assert_eq!(
            target["true_peak_ceiling_dbtp_hundredths"], -100,
            "{profile}"
        );
    }
    let opened = client
        .call_tool(
            CallToolRequestParams::new("get_capability").with_arguments(
                json!({"name": "get_delivery_profiles"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    // The description is one sentence, so the published summary is all of it.
    let summary = opened.structured_content.as_ref().unwrap()["capability"]["summary"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(
        summary.ends_with("bitrates, and the loudness target normalization and QC read."),
        "{summary}"
    );

    let short = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"start_frame": 0, "end_frame": 1}),
    )
    .await;
    assert_eq!(short.is_error, Some(true), "{short:?}");
    assert_eq!(
        short.content[0].as_text().unwrap().text,
        "get_audio_qc needs at least one 400 ms gating block (19200 sample frames); got 1600"
    );

    let report = invoke_capability(&client, "get_audio_qc", json!({})).await;
    assert_eq!(report.is_error, Some(false), "{report:?}");
    let body = report.structured_content.as_ref().unwrap();
    assert_eq!(body["evidence_only"], true);
    assert_eq!(body["applied"], false);
    assert_eq!(body["timeline_revision"], revision);
    assert!(
        body.get("stage").is_none(),
        "a mix measurement has no stage"
    );
    assert!(body.get("full_resolution").is_none());
    let qc = &body["report"];
    assert_eq!(qc["evidence_only"], true);
    assert_eq!(qc["range"], json!({"start": 0, "end": duration}));
    assert_eq!(qc["provenance"]["engine"], "kinewright_audio_qc_v1");
    assert_eq!(qc["provenance"]["measurement_rate"], 48_000);
    assert!(qc["target"].is_null(), "no profile, no target: {qc}");
    assert_eq!(body["exceptions"], qc["exceptions"]);
    assert_integer_leaves("envelope", body);
    // A15: the four text lines of §4.1, none of them quoted JSON.
    let text = report.content[0].as_text().unwrap().text.clone();
    let lines = text.lines().collect::<Vec<_>>();
    assert!(lines.len() >= 3, "{text}");
    assert!(
        lines[0].starts_with(&format!(
            "audio_qc range=0..{duration} profile=none target=none±none ceiling=none technical_pass="
        )),
        "{text}"
    );
    assert!(lines[1].starts_with("master lufs="), "{text}");
    assert!(
        lines[1].contains(" true_peak=") && lines[1].contains(" frames=96000"),
        "{text}"
    );
    assert!(lines[2].starts_with("balance="), "{text}");
    assert!(lines[2].contains(" clipping L samples="), "{text}");
    for line in &lines[3..] {
        assert!(line.starts_with("exception "), "{text}");
    }
    assert!(!text.contains('"'), "{text}");
    let assumptions = body["assumptions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|assumption| assumption.as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(assumptions.len(), 4, "{assumptions:#?}");
    assert!(assumptions[0].starts_with("Measured at 48 kHz stereo"));
    assert!(
        assumptions[3].ends_with("technical_pass is not export_ready."),
        "{assumptions:#?}"
    );

    let judged =
        invoke_capability(&client, "get_audio_qc", json!({"profile": "youtube1080p"})).await;
    assert_eq!(judged.is_error, Some(false), "{judged:?}");
    let body = judged.structured_content.as_ref().unwrap();
    assert_eq!(
        body["report"]["target"],
        json!({
            "integrated_lufs_hundredths": -1_400,
            "tolerance_lu_hundredths": 100,
            "true_peak_ceiling_dbtp_hundredths": -100
        })
    );
    assert_integer_leaves("envelope", body);
    let assumptions = body["assumptions"].as_array().unwrap();
    assert_eq!(assumptions.len(), 5, "{assumptions:#?}");
    assert!(
        assumptions[3]
            .as_str()
            .unwrap()
            .contains("get_delivery_profiles")
    );
    let text = judged.content[0].as_text().unwrap().text.clone();
    assert!(
        text.starts_with(&format!(
            "audio_qc range=0..{duration} profile=youtube_1080p target=-1400±100 ceiling=-100 technical_pass="
        )),
        "{text}"
    );

    // Whatever was measured, nothing moved.
    assert_eq!(
        query_document(&core),
        before,
        "get_audio_qc must never mutate the timeline"
    );
    assert_eq!(
        invoke_capability(&client, "get_color_context", json!({}))
            .await
            .structured_content
            .as_ref()
            .unwrap()["timeline_revision"]
            .as_u64()
            .unwrap(),
        revision,
        "an evidence-only measurement must leave the revision unchanged"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU3 §7 items A13–A15 (agent half): `get_audio_qc` measures the real mix.
///
/// On the 440 Hz fixture the master reads a programme loudness with its true
/// peak at or above its sample peak, no short-term maximum and no range on a
/// 2 s programme, a centred balance, no clipping, and no exception; a −6 dB
/// track gain moves loudness and both peaks by −600 hundredths; a streaming
/// profile raises exactly the out-of-tolerance warning; exactly one gating
/// block measures while one frame is refused; and a muted track is digital
/// silence — `integrated: null` with the lone `audio_silent` warning and
/// `technical_pass` still true. `get_audio_levels` carries the same four new
/// fields and the same sub-block refusal.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au3_get_audio_qc_measures_the_real_mix() {
    let generated = au3_sine_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let document = single_clip_document(asset);
    let duration = document.duration.0;
    assert_eq!(duration, 60, "the fixture is exactly 60 frames at 30 fps");
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let baseline = invoke_capability(&client, "get_audio_qc", json!({})).await;
    assert_eq!(
        baseline.is_error,
        Some(false),
        "get_audio_qc must measure the real mix: {baseline:?}"
    );
    let qc = baseline.structured_content.as_ref().unwrap()["report"].clone();
    let master = &qc["master"];
    assert_eq!(master["sample_rate"], 48_000, "{master}");
    assert_eq!(master["channels"], 2, "{master}");
    assert_eq!(master["sample_frames"], 96_000, "{master}");
    let before = master["integrated_lufs_hundredths"]
        .as_i64()
        .expect("a -18 dBFS sine measures a programme loudness");
    let sample_peak = master["sample_peak_dbfs_hundredths"].as_i64().unwrap();
    let true_peak = master["true_peak_dbtp_hundredths"]
        .as_i64()
        .expect("a non-silent programme has a true peak");
    assert!(
        true_peak >= sample_peak,
        "true peak {true_peak} reads at or above the sample peak {sample_peak}"
    );
    let momentary = master["momentary_max_lufs_hundredths"]
        .as_i64()
        .expect("a 2 s programme has complete 400 ms windows");
    assert!(
        momentary + 1 >= before,
        "the loudest window {momentary} is at or above the gated mean {before}"
    );
    assert!(
        master["short_term_max_lufs_hundredths"].is_null(),
        "{master}"
    );
    assert!(master["loudness_range_lu_hundredths"].is_null(), "{master}");
    // A mono sine panned centre lands equally on both channels.
    let balance = qc["channel_balance_lu_hundredths"].as_i64().unwrap();
    assert!(balance.abs() <= 5, "balance {balance}");
    for side in ["left", "right"] {
        assert_eq!(qc["clipping"][side]["clipped_runs"], 0, "{qc}");
        assert_eq!(qc["clipping"][side]["over_full_scale_samples"], 0, "{qc}");
    }
    assert!(qc["leading_silence_frames"].as_i64().unwrap() <= 3, "{qc}");
    assert!(qc["trailing_silence_frames"].as_i64().unwrap() <= 3, "{qc}");
    assert_eq!(qc["exceptions"], json!([]), "{qc}");
    assert_eq!(qc["technical_pass"], true);

    let judged =
        invoke_capability(&client, "get_audio_qc", json!({"profile": "youtube1080p"})).await;
    assert_eq!(judged.is_error, Some(false), "{judged:?}");
    let qc = judged.structured_content.as_ref().unwrap()["report"].clone();
    assert_eq!(qc["target"]["integrated_lufs_hundredths"], -1_400);
    let exceptions = qc["exceptions"].as_array().unwrap();
    assert_eq!(exceptions.len(), 1, "{exceptions:?}");
    assert_eq!(exceptions[0]["code"], "audio_loudness_out_of_tolerance");
    assert_eq!(exceptions[0]["severity"], "warning");
    assert_eq!(exceptions[0]["field"], "integrated_lufs_hundredths");
    assert_eq!(exceptions[0]["observed"], before.to_string());
    assert_eq!(exceptions[0]["allowed"], "-1500..=-1300");
    assert_eq!(qc["technical_pass"], true);
    let text = judged.content[0].as_text().unwrap().text.clone();
    assert!(
        text.contains(&format!("exception Warning audio_loudness_out_of_tolerance integrated_lufs_hundredths observed={before} allowed=-1500..=-1300")),
        "{text}"
    );
    let mastered =
        invoke_capability(&client, "get_audio_qc", json!({"profile": "source_master"})).await;
    assert_eq!(mastered.is_error, Some(false), "{mastered:?}");
    assert_eq!(
        mastered.structured_content.as_ref().unwrap()["report"]["target"]["integrated_lufs_hundredths"],
        -2_300
    );

    let one_block = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"start_frame": 0, "end_frame": 12}),
    )
    .await;
    assert_eq!(one_block.is_error, Some(false), "{one_block:?}");
    let qc = one_block.structured_content.as_ref().unwrap()["report"].clone();
    assert_eq!(qc["master"]["sample_frames"], 19_200, "{qc}");
    assert!(
        qc["master"]["integrated_lufs_hundredths"].is_i64(),
        "one complete block is gated in: {qc}"
    );
    let over_long = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"start_frame": 0, "end_frame": 600}),
    )
    .await;
    assert_eq!(over_long.is_error, Some(false), "{over_long:?}");
    let over_long_text = over_long.content[0].as_text().unwrap().text.clone();
    assert!(
        over_long_text.starts_with("audio_qc range=0..60 "),
        "{over_long_text}"
    );
    assert_eq!(
        over_long.structured_content.as_ref().unwrap()["report"]["master"]["sample_frames"],
        96_000,
        "{over_long_text}"
    );
    let one_frame = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"start_frame": 0, "end_frame": 1}),
    )
    .await;
    assert_eq!(one_frame.is_error, Some(true), "{one_frame:?}");
    assert_eq!(
        one_frame.content[0].as_text().unwrap().text,
        "get_audio_qc needs at least one 400 ms gating block (19200 sample frames); got 1600"
    );
    let levels_short = invoke_capability(
        &client,
        "get_audio_levels",
        json!({"start_frame": 0, "end_frame": 1}),
    )
    .await;
    assert_eq!(levels_short.is_error, Some(true), "{levels_short:?}");
    assert_eq!(
        levels_short.content[0].as_text().unwrap().text,
        "get_audio_levels needs at least one 400 ms gating block (19200 sample frames); got 1600"
    );

    // -60 tenth-dB is -6 dB, so loudness and both peaks fall by 600.
    let prepared = prepare_plan(
        &client,
        0,
        json!([{
            "op": "set_track_mix",
            "track": 1,
            "gain_tenth_db": -60,
            "pan_percent": 0,
            "mute": false,
            "solo": false
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    let attenuated = invoke_capability(&client, "get_audio_qc", json!({})).await;
    assert_eq!(attenuated.is_error, Some(false), "{attenuated:?}");
    let body = attenuated.structured_content.as_ref().unwrap();
    assert_eq!(body["timeline_revision"], 1);
    let master = &body["report"]["master"];
    let after = master["integrated_lufs_hundredths"].as_i64().unwrap();
    assert!(
        (after - before + 600).abs() <= 5,
        "a -60 tenth-dB track gain must move the master by -600 LUFS hundredths, \
         measured {before} -> {after}"
    );
    let after_true_peak = master["true_peak_dbtp_hundredths"].as_i64().unwrap();
    assert!(
        (after_true_peak - true_peak + 600).abs() <= 5,
        "true peak {true_peak} -> {after_true_peak}"
    );
    let after_sample_peak = master["sample_peak_dbfs_hundredths"].as_i64().unwrap();
    assert!(
        (after_sample_peak - sample_peak + 600).abs() <= 5,
        "sample peak {sample_peak} -> {after_sample_peak}"
    );

    let levels = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(levels.is_error, Some(false), "{levels:?}");
    let levels_text = levels.content[0].as_text().unwrap().text.clone();
    let master_line = levels_text
        .lines()
        .find(|line| line.starts_with("master "))
        .unwrap();
    assert!(
        master_line.contains(&format!(
            " momentary_max={}",
            master["momentary_max_lufs_hundredths"].as_i64().unwrap()
        )) && master_line.contains(" short_term_max=none lra=none true_peak=")
            && master_line.ends_with(&format!("true_peak={after_true_peak}")),
        "{master_line}"
    );

    let prepared = prepare_plan(
        &client,
        1,
        json!([{
            "op": "set_track_mix",
            "track": 1,
            "gain_tenth_db": 0,
            "pan_percent": 0,
            "mute": true,
            "solo": false
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    let muted =
        invoke_capability(&client, "get_audio_qc", json!({"profile": "youtube1080p"})).await;
    assert_eq!(muted.is_error, Some(false), "{muted:?}");
    let qc = muted.structured_content.as_ref().unwrap()["report"].clone();
    assert!(qc["master"]["integrated_lufs_hundredths"].is_null(), "{qc}");
    assert!(
        qc["master"]["sample_peak_dbfs_hundredths"].is_null(),
        "{qc}"
    );
    assert!(qc["master"]["true_peak_dbtp_hundredths"].is_null(), "{qc}");
    assert!(qc["channel_balance_lu_hundredths"].is_null(), "{qc}");
    let exceptions = qc["exceptions"].as_array().unwrap();
    assert_eq!(
        exceptions.len(),
        1,
        "audio_silent suppresses the target checks: {exceptions:?}"
    );
    assert_eq!(exceptions[0]["code"], "audio_silent");
    assert_eq!(exceptions[0]["severity"], "warning");
    assert_eq!(qc["technical_pass"], true);
    let text = muted.content[0].as_text().unwrap().text.clone();
    assert!(
        text.contains("master lufs=none momentary_max=none short_term_max=none lra=none true_peak=none peak=none frames=96000"),
        "{text}"
    );
    assert!(
        text.contains("exception Warning audio_silent integrated_lufs_hundredths observed=none allowed=> -7000"),
        "{text}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU5 §7 A15: `get_audio_repair` is integer-reported, evidence-only and
/// revision-gated over the live endpoint.
///
/// The closed argument schema, the published first sentence, the stale
/// envelope, the inverted range and the two-point refusal need no decoder and
/// come first; the measurement itself runs on the real 440 Hz fixture, whose
/// steady tone is the honest worst case for a percentile floor — a signal with
/// no silence in it, where the 10th percentile is not a noise floor at all and
/// the SNR reads near zero. That is exactly the bias rule 21 makes the first
/// sentence carry, so the test asserts the direction rather than a number.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au5_get_audio_repair_is_evidence_only_and_revision_gated() {
    let generated = au3_sine_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let document = single_clip_document(asset);
    let duration = document.duration.0;
    assert_eq!(duration, 60, "the fixture is exactly 60 frames at 30 fps");
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let before = query_document(&core);
    let revision = invoke_capability(&client, "get_color_context", json!({}))
        .await
        .structured_content
        .as_ref()
        .unwrap()["timeline_revision"]
        .as_u64()
        .unwrap();

    let opened = client
        .call_tool(
            CallToolRequestParams::new("get_capability").with_arguments(
                json!({"name": "get_audio_repair"})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(opened.is_error, Some(false));
    let opened = opened.structured_content.as_ref().unwrap();
    assert_eq!(opened["capability"]["kind"], "inspector");
    let properties = opened["input_schema"]["properties"].as_object().unwrap();
    for present in [
        "expected_revision",
        "start_frame",
        "end_frame",
        "track",
        "bus",
    ] {
        assert!(properties.contains_key(present), "missing {present}");
    }
    assert_eq!(properties.len(), 5, "{opened}");
    assert_eq!(opened["input_schema"]["additionalProperties"], json!(false));
    let summary = opened["capability"]["summary"].as_str().unwrap();
    assert!(
        summary.starts_with("Measures a percentile noise floor, percentile SNR"),
        "{summary}"
    );
    assert!(
        summary.contains("10th-percentile short window, not a detected silence"),
        "{summary}"
    );
    assert!(
        summary.contains("higher floor and a lower SNR"),
        "the bias direction is what a planner needs: {summary}"
    );

    // A stale revision is the uniform envelope, refused before any decode.
    let stale = invoke_capability(
        &client,
        "get_audio_repair",
        json!({"expected_revision": revision + 7}),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));
    let stale_body = stale.structured_content.as_ref().unwrap();
    assert_eq!(stale_body["code"], "stale_revision");
    assert_eq!(stale_body["applied"], false);
    assert_eq!(stale_body["evidence_only"], true);
    assert_eq!(stale_body["details"]["expected_revision"], revision + 7);
    assert_eq!(stale_body["details"]["actual_revision"], revision);

    let inverted = invoke_capability(
        &client,
        "get_audio_repair",
        json!({"start_frame": 30, "end_frame": 10}),
    )
    .await;
    assert_eq!(inverted.is_error, Some(true));
    assert_eq!(
        inverted.content[0].as_text().unwrap().text,
        "get_audio_repair needs start_frame < end_frame; got 30..10"
    );

    // The point rule is `get_audio_spectrum`': at most one of track and bus.
    let both = invoke_capability(&client, "get_audio_repair", json!({"track": 1, "bus": 1})).await;
    assert_eq!(both.is_error, Some(true));
    assert_eq!(
        both.content[0].as_text().unwrap().text,
        "get_audio_repair takes at most one of track and bus"
    );

    let unknown = client
        .call_tool(
            CallToolRequestParams::new("invoke_capability").with_arguments(
                json!({"name": "get_audio_repair", "arguments": {"start_fram": 0}})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await;
    assert!(unknown.is_err(), "{unknown:?}");

    let report = invoke_capability(&client, "get_audio_repair", json!({})).await;
    assert_eq!(report.is_error, Some(false), "{report:?}");
    let body = report.structured_content.as_ref().unwrap();
    assert_eq!(
        body.as_object().unwrap().keys().collect::<Vec<_>>(),
        vec!["report", "timeline_revision"],
        "{body}"
    );
    assert_eq!(body["timeline_revision"], revision);
    assert_integer_leaves("envelope", body);
    let repair = &body["report"];
    assert_eq!(repair["evidence_only"], true);
    assert_eq!(repair["range"], json!({"start": 0, "end": duration}));
    assert_eq!(repair["point"], json!("master"));
    assert_eq!(repair["sample_rate"], 48_000);
    assert_eq!(repair["sample_frames"], 96_000);
    assert_eq!(repair["window_milliseconds"], 10);
    assert_eq!(repair["provenance"]["engine"], "kinewright_audio_repair_v1");
    assert!(
        repair.get("export_ready").is_none(),
        "an evidence report never carries an export gate: {repair}"
    );
    let windows = repair["windows"].as_i64().unwrap();
    assert!(
        (190..=200).contains(&windows),
        "a 2 s programme holds 200 whole 10 ms windows: {repair}"
    );
    let floor = repair["noise_floor_dbfs_hundredths"].as_i64().unwrap();
    let signal = repair["signal_dbfs_hundredths"].as_i64().unwrap();
    let snr = repair["snr_db_hundredths"].as_i64().unwrap();
    assert_eq!(snr, signal - floor, "the SNR is the difference: {repair}");
    assert!(
        snr < 300,
        "a signal with no silence in it reads a near-zero SNR, which is the \
         percentile bias rule 21 publishes: {repair}"
    );
    assert_eq!(repair["hum_50_excess_db_hundredths"], 0, "{repair}");
    assert_eq!(repair["hum_60_excess_db_hundredths"], 0, "{repair}");
    // The click density is derived from the count, not measured twice.
    let clicks = repair["click_count"].as_i64().unwrap();
    assert_eq!(
        repair["click_density_per_minute"].as_i64().unwrap(),
        clicks * 60 * 48_000 / 96_000,
        "{repair}"
    );
    for harmonics in [
        "hum_50_harmonic_excess_db_hundredths",
        "hum_60_harmonic_excess_db_hundredths",
    ] {
        assert_eq!(
            repair[harmonics].as_array().unwrap().len(),
            4,
            "four harmonics or none: {repair}"
        );
    }

    let text = report.content[0].as_text().unwrap().text.clone();
    assert!(
        text.starts_with(&format!(
            "audio_repair range=0..60 point=master sample_rate=48000 sample_frames=96000 window=10ms windows={windows}"
        )),
        "{text}"
    );
    assert!(
        text.contains(
            "10th-percentile 10 ms window and the signal the 90th, not a detected silence"
        ),
        "{text}"
    );
    assert!(text.contains("in dBFS hundredths"), "{text}");
    assert!(text.contains("evidence_only=true"), "{text}");
    assert!(!text.contains('"'), "{text}");

    // One track's stem is a legal point, and so is a bus.
    let on_track = invoke_capability(&client, "get_audio_repair", json!({"track": 1})).await;
    assert_eq!(on_track.is_error, Some(false), "{on_track:?}");
    assert_eq!(
        on_track.structured_content.as_ref().unwrap()["report"]["point"],
        json!({"track": 1}),
        "{on_track:?}"
    );

    // Nothing on this path moved the document or the revision.
    assert_eq!(
        serde_json::to_string(&query_document(&core)).unwrap(),
        serde_json::to_string(&before).unwrap(),
        "an inspector never edits"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU5 §7 A16: `effect_documentation`'s profile hatch, over the live endpoint.
///
/// The five spliced tools carry the pattern sentence exactly once and no
/// `profile_band` row at all, and the sentence's bounds come from the Core
/// descriptor rather than a literal, so §2.1's table and the published prose
/// cannot drift. The saving the hatch buys is asserted against the enumeration
/// it replaces, built here from the same descriptor.
#[test]
fn au5_effect_documentation_hatches_the_noise_profile() {
    let tools = kinewright_agent::operation_tools().unwrap();
    let denoise = kinewright_core::effect_descriptor("audio_denoise")
        .expect("AU5 Part A registers the denoiser");
    let bands = denoise
        .parameters
        .iter()
        .filter(|parameter| kinewright_core::is_noise_profile_parameter(parameter.name))
        .collect::<Vec<_>>();
    assert_eq!(bands.len(), 31, "AU5 §2.1: 31 profile rows");
    let enumerated = bands
        .iter()
        .map(|parameter| {
            format!(
                "{}={}..={}, neutral {}",
                parameter.name, parameter.min, parameter.max, parameter.neutral
            )
        })
        .collect::<Vec<_>>()
        .join(", ");

    for name in [
        "add_effect",
        "insert_effect",
        "set_effect_param",
        "set_effect_keyframes",
        "clear_effect_keyframes",
    ] {
        let description = tools
            .iter()
            .find(|definition| definition.tool.name == name)
            .expect("every spliced effect tool is generated")
            .tool
            .description
            .as_deref()
            .expect("every generated tool carries a description")
            .to_owned();
        assert!(
            description.contains("audio_denoise("),
            "{name} must document the new descriptor"
        );
        assert!(
            !description.contains("profile_band0") && !description.contains("profile_band1"),
            "{name} must never enumerate a profile row"
        );
        assert_eq!(
            description.matches("profile_band{01..31}_tenth_db").count(),
            1,
            "{name} carries the pattern sentence exactly once"
        );
        assert!(
            description.contains(
                "profile_band{01..31}_tenth_db=-1200..=0, neutral -1200, one per ISO third-octave centre 20 Hz..20 kHz low to high; write all 31 or none; learn them with plan_dialogue_repair"
            ),
            "{name}: {description}"
        );
        assert!(
            !description.contains(&enumerated),
            "{name} must not carry the enumeration"
        );
        let first = description
            .find("; audio_denoise(")
            .expect("the three AU5 descriptors are appended after audio_true_peak_limiter");
        let after = description
            .find("; shape(")
            .expect("the shape's look is the next descriptor");
        assert!(description[after..].contains(". cube_lut additionally requires"));
        assert_eq!(
            after - first,
            758,
            "{name}: AU5's three descriptor sections must measure 758 B"
        );
        let pattern = description
            .split_once("profile_band{01..31}")
            .map(|(_, rest)| {
                rest.split_once("plan_dialogue_repair")
                    .map_or(rest.len(), |(head, _)| {
                        head.len() + "plan_dialogue_repair".len()
                    })
            })
            .unwrap()
            + "profile_band{01..31}".len();
        assert!(
            pattern * 4 < enumerated.len(),
            "{name}: pattern {pattern} B against enumerated {} B",
            enumerated.len()
        );
    }
}

/// AU3 §6.3 / §7 B11: the normalization planner converges through the real
/// engine, and what it commits is a true-peak limiter.
///
/// The plan is built by measuring, applying, and re-measuring the candidate in
/// memory, so a planner that emitted the wrong node would still converge on
/// *loudness*; the true-peak assertion is what separates the two. The
/// committed bus is read back from the document — node names, ids, and the
/// limiter's four parameters — and then the mix is re-measured through
/// `get_audio_levels`, whose master line carries the decoded true peak AU3
/// Part A added.
///
/// F17b: the bus declares 5 ms of `CHAIN_LOOKAHEAD_MILLISECONDS`' 20 ms
/// budget, so committing it re-cues a running playback exactly once.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au3_plan_audio_normalization_converges_through_the_real_engine() {
    let generated = au3_sine_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let planned = invoke_capability(
        &client,
        "plan_audio_normalization",
        json!({
            "track_ids": [1],
            "target_lufs_hundredths": -1_600,
            "maximum_sample_peak_dbfs_hundredths": -100,
            "tolerance_hundredths": 100
        }),
    )
    .await;
    assert_eq!(
        planned.is_error,
        Some(false),
        "the planner must converge on the real 440 Hz fixture: {planned:?}"
    );
    let body = planned.structured_content.as_ref().unwrap();
    let revision = body["timeline_revision"].as_u64().unwrap();
    assert_eq!(body["lossy_codec_peak_headroom_hundredths"], 200);
    assert_eq!(body["processing_ceiling_dbfs_hundredths"], -300);
    // The predicted measurement carries AU3's true peak through `AudioLoudness`.
    assert!(
        body["predicted"]["true_peak_dbtp_hundredths"].is_i64(),
        "{body}"
    );
    let predicted = body["predicted"]["integrated_lufs_hundredths"]
        .as_i64()
        .expect("a converged plan predicts a programme loudness");
    assert!(
        (predicted + 1_600).abs() <= 100,
        "the plan is only returned inside the tolerance: {predicted}"
    );

    let plan_id = body["prepared_edit_plan"]["plan_id"].clone();
    let committed = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"plan_id": plan_id, "expected_revision": revision})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );

    let document = query_document(&core);
    let bus = document
        .audio_mix
        .buses
        .last()
        .expect("the plan commits one delivery bus");
    assert_eq!(bus.name, "Delivery normalization");
    assert_eq!(bus.tracks, vec![TrackId(1)]);
    let names = bus
        .effects
        .iter()
        .map(|effect| effect.name.as_str())
        .collect::<Vec<_>>();
    assert!(
        !names.contains(&"audio_limiter"),
        "the legacy clamp must not reach a committed document: {names:?}"
    );
    assert_eq!(names.last(), Some(&"audio_true_peak_limiter"), "{names:?}");
    let limiter = bus.effects.last().unwrap();
    for (parameter, value) in [
        ("ceiling_tenth_db", -30),
        ("lookahead_milliseconds", 5),
        ("release_milliseconds", 50),
        ("true_peak", 1),
    ] {
        assert_eq!(
            limiter.static_integer_parameter(parameter),
            Some(value),
            "{parameter}"
        );
    }
    assert_eq!(
        kinewright_core::chain_lookahead_milliseconds(&bus.effects),
        5,
        "F17b: one re-cue, 5 ms of the 20 ms budget"
    );

    let levels = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(levels.is_error, Some(false), "{levels:?}");
    let master = &levels.structured_content.as_ref().unwrap()["report"]["master"];
    let integrated = master["integrated_lufs_hundredths"]
        .as_i64()
        .expect("the normalized master is not silent");
    assert!(
        (integrated + 1_600).abs() <= 100,
        "master {integrated} is outside -1600 +/- 100"
    );
    let true_peak = master["true_peak_dbtp_hundredths"]
        .as_i64()
        .expect("the normalized master has a true peak");
    assert!(
        true_peak <= -100,
        "the true-peak limiter must hold the requested ceiling: {true_peak}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU3 §6.3 / §7 B11, review nit: the same planner path on hot, high-crest
/// material, where the true-peak limiter is doing real work.
///
/// The sibling test above converges on the steady sine, whose normalized peak
/// sits about 13 dB under the processing ceiling — so its `true_peak <= -100`
/// assertion would hold even with the limiter bypassed. `au3_hot_sine_media`
/// has a peak-to-loudness ratio near 17 dB, so at the same -1600 / -100 / 100
/// contract the gain the planner needs pushes the programme peak *over* the
/// ceiling and the limiter has to pull it back. The proof is differential: the
/// committed bus is re-upserted with its last node removed and the mix is
/// measured again, so the number compared against is the same chain, the same
/// compressor, and the same gain, with only the limiter gone.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au3_plan_audio_normalization_engages_the_true_peak_limiter_on_hot_material() {
    let generated = au3_hot_sine_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    // The fixture as the engine measures it, before any processing.
    let source = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(source.is_error, Some(false), "{source:?}");
    let source_master = &source.structured_content.as_ref().unwrap()["report"]["master"];
    let source_lufs = source_master["integrated_lufs_hundredths"]
        .as_i64()
        .expect("the hot fixture is not silent");
    let source_sample_peak = source_master["sample_peak_dbfs_hundredths"]
        .as_i64()
        .expect("the hot fixture has a sample peak");
    let source_true_peak = source_master["true_peak_dbtp_hundredths"]
        .as_i64()
        .expect("the hot fixture has a true peak");
    println!(
        "au3 hot fixture: integrated={source_lufs} sample_peak={source_sample_peak} true_peak={source_true_peak} peak_to_loudness={}",
        source_true_peak - source_lufs
    );
    assert!(
        source_true_peak - source_lufs > 1_300,
        "the fixture only engages the limiter if its peak-to-loudness ratio clears \
         ceiling - target = 1300 hundredths: {source_true_peak} over {source_lufs}"
    );

    let planned = invoke_capability(
        &client,
        "plan_audio_normalization",
        json!({
            "track_ids": [1],
            "target_lufs_hundredths": -1_600,
            "maximum_sample_peak_dbfs_hundredths": -100,
            "tolerance_hundredths": 100
        }),
    )
    .await;
    assert_eq!(
        planned.is_error,
        Some(false),
        "the planner must converge on the hot fixture too: {planned:?}"
    );
    let body = planned.structured_content.as_ref().unwrap();
    let revision = body["timeline_revision"].as_u64().unwrap();
    assert_eq!(body["processing_ceiling_dbfs_hundredths"], -300);
    let current_lufs = body["current"]["integrated_lufs_hundredths"]
        .as_i64()
        .unwrap();
    let current_peak = body["current"]["sample_peak_dbfs_hundredths"]
        .as_i64()
        .unwrap();
    let predicted_lufs = body["predicted"]["integrated_lufs_hundredths"]
        .as_i64()
        .expect("a converged plan predicts a programme loudness");
    let predicted_peak = body["predicted"]["true_peak_dbtp_hundredths"]
        .as_i64()
        .expect("a converged plan predicts a true peak");
    assert!(
        (predicted_lufs + 1_600).abs() <= 100,
        "the plan is only returned inside the tolerance: {predicted_lufs}"
    );
    println!(
        "au3 hot plan: current={current_lufs} predicted={predicted_lufs} predicted_true_peak={predicted_peak}"
    );

    let plan_id = body["prepared_edit_plan"]["plan_id"].clone();
    let committed = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"plan_id": plan_id, "expected_revision": revision})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );

    let document = query_document(&core);
    let bus = document
        .audio_mix
        .buses
        .last()
        .expect("the plan commits one delivery bus")
        .clone();
    let names = bus
        .effects
        .iter()
        .map(|effect| effect.name.as_str())
        .collect::<Vec<_>>();
    assert!(
        !names.contains(&"audio_limiter"),
        "the legacy clamp must not reach a committed document: {names:?}"
    );
    assert_eq!(names.last(), Some(&"audio_true_peak_limiter"), "{names:?}");
    assert_eq!(
        kinewright_core::chain_lookahead_milliseconds(&bus.effects),
        5,
        "F17b: one re-cue, 5 ms of the 20 ms budget"
    );
    let compressor = bus
        .effects
        .first()
        .expect("the positive-gain branch leads with the compressor");
    assert_eq!(compressor.name, "audio_compressor");
    assert_eq!(
        compressor.static_integer_parameter("ratio_hundredths"),
        Some(400),
        "the hot fixture must take the compression-required branch: {:?}",
        compressor.parameters
    );
    let planned_gain_tenth_db = bus
        .effects
        .iter()
        .filter_map(|effect| match effect.name.as_str() {
            "audio_compressor" => effect.static_integer_parameter("makeup_gain_tenth_db"),
            "audio_gain" => effect.static_integer_parameter("gain_tenth_db"),
            _ => None,
        })
        .sum::<i64>();
    println!(
        "au3 hot chain: {names:?} planned_gain_tenth_db={planned_gain_tenth_db} compressor_threshold_tenth_db={:?}",
        compressor.static_integer_parameter("threshold_tenth_db")
    );
    assert!(
        current_peak + planned_gain_tenth_db * 10 > -300,
        "measured peak {current_peak} plus {planned_gain_tenth_db} tenth dB must clear the -300 processing ceiling"
    );

    // What the committed chain, limiter included, actually measures.
    let levels = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(levels.is_error, Some(false), "{levels:?}");
    let master = &levels.structured_content.as_ref().unwrap()["report"]["master"];
    let limited_integrated = master["integrated_lufs_hundredths"]
        .as_i64()
        .expect("the normalized master is not silent");
    assert!(
        (limited_integrated + 1_600).abs() <= 100,
        "master {limited_integrated} is outside -1600 +/- 100"
    );
    let limited_true_peak = master["true_peak_dbtp_hundredths"]
        .as_i64()
        .expect("the normalized master has a true peak");
    assert!(
        limited_true_peak <= -100,
        "the true-peak limiter must hold the requested ceiling: {limited_true_peak}"
    );

    let mut unlimited_bus = bus.clone();
    let removed = unlimited_bus
        .effects
        .pop()
        .expect("the limiter is the node under test");
    assert_eq!(removed.name, "audio_true_peak_limiter");
    let prepared = prepare_plan(
        &client,
        revision + 1,
        json!([{
            "op": "upsert_audio_bus",
            "bus": serde_json::to_value(&unlimited_bus).unwrap()
        }]),
    )
    .await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(revision + 1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    assert_eq!(
        query_document(&core)
            .audio_mix
            .buses
            .last()
            .unwrap()
            .effects
            .last()
            .unwrap()
            .name,
        "audio_compressor",
        "the comparison chain must be the committed one minus its limiter"
    );

    let levels = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(levels.is_error, Some(false), "{levels:?}");
    let master = &levels.structured_content.as_ref().unwrap()["report"]["master"];
    let unlimited_true_peak = master["true_peak_dbtp_hundredths"]
        .as_i64()
        .expect("the unlimited master has a true peak");
    let unlimited_integrated = master["integrated_lufs_hundredths"].as_i64().unwrap();
    println!(
        "au3 hot delivery: limited integrated={limited_integrated} true_peak={limited_true_peak}; unlimited integrated={unlimited_integrated} true_peak={unlimited_true_peak}; reduction={}",
        unlimited_true_peak - limited_true_peak
    );
    assert!(
        unlimited_true_peak - limited_true_peak >= 200,
        "the limiter must move the delivered peak: limited {limited_true_peak}, unlimited {unlimited_true_peak}"
    );
    assert!(
        unlimited_true_peak > -100,
        "without the limiter the same gain overshoots the requested ceiling: {unlimited_true_peak}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU3 §6.1/§6.2/§6.4 and §7 B10: `queue_export` normalizes and the job record
/// carries both the report and the decoded measurement of the written file.
///
/// This is the whole Part B agent path end to end through the real engine: the
/// request's `normalize_loudness` becomes `settings.loudness_normalization =
/// profile.loudness_target()`, the export reports what its normalization step
/// did, the finished file is decoded and measured against that same target,
/// and `get_export_jobs` renders §6.4's two lines. A `NotImplemented` failure
/// here means the media half of Part B is missing, not that this path is a
/// stub.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(clippy::too_many_lines)]
async fn au3_queue_export_normalizes_and_verifies_audio() {
    let generated = au3_sine_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let directory = std::env::temp_dir().join(format!(
        "kinewright-au3-queue-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let output = directory.join("normalized.mp4");

    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server =
        McpServer::start_with_exporter(core.clone(), media.clone(), media.clone(), media.clone())
            .unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let profiles = invoke_capability(&client, "get_delivery_profiles", json!({})).await;
    let published = profiles.structured_content.as_ref().unwrap()["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["id"] == "source_master")
        .cloned()
        .expect("source_master is published");
    assert_eq!(
        published["loudness_target"]["integrated_lufs_hundredths"],
        kinewright_core::DeliveryProfile::SourceMaster
            .loudness_target()
            .integrated_lufs_hundredths
    );

    let queued = invoke_capability(
        &client,
        "queue_export",
        json!({
            "expected_revision": 0,
            "output_path": output,
            "profile": "source_master",
            "verify": false,
            "normalize_loudness": true
        }),
    )
    .await;
    assert_eq!(
        queued.is_error,
        Some(false),
        "{:?}",
        queued.structured_content
    );

    let deadline = std::time::Instant::now() + Duration::from_secs(180);
    let job = loop {
        let jobs = invoke_capability(&client, "get_export_jobs", json!({})).await;
        assert_eq!(jobs.is_error, Some(false), "{jobs:?}");
        let record = jobs.structured_content.as_ref().unwrap()["jobs"][0].clone();
        let text = jobs.content[0].as_text().unwrap().text.clone();
        if matches!(
            record["state"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            break (record, text);
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the export never settled: {record}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let (record, text) = job;
    assert_eq!(record["state"], "completed", "{record}");
    assert_eq!(record["error"], serde_json::Value::Null);
    assert!(
        output.is_file(),
        "the deliverable is where it was asked for"
    );

    // AU3 §5.2: the export reported what its normalization step did.
    let report = record["audio_report"].clone();
    let target = kinewright_core::DeliveryProfile::SourceMaster.loudness_target();
    assert_eq!(
        report["target"]["integrated_lufs_hundredths"], target.integrated_lufs_hundredths,
        "{record}"
    );
    assert_eq!(
        report["skipped_reason"],
        serde_json::Value::Null,
        "{record}"
    );
    assert_eq!(report["on_target"], true, "{record}");
    let after = report["after"]["integrated_lufs_hundredths"]
        .as_i64()
        .unwrap();
    assert!(
        (after - i64::from(target.integrated_lufs_hundredths)).abs()
            <= i64::from(target.tolerance_lu_hundredths),
        "the pre-encode master is on target: {after}"
    );

    assert_eq!(
        record["audio_verification_unavailable_reason"],
        serde_json::Value::Null,
        "{record}"
    );
    let verification = record["audio_verification"].clone();
    assert_eq!(
        verification["target"]["integrated_lufs_hundredths"],
        target.integrated_lufs_hundredths
    );
    assert_eq!(verification["sample_rate"], 48_000);
    assert_eq!(verification["channels"], 2);
    assert_eq!(verification["technical_pass"], true, "{verification}");
    let decoded = verification["measured"]["integrated_lufs_hundredths"]
        .as_i64()
        .expect("the written file is not silent");
    assert!(
        (decoded - i64::from(target.integrated_lufs_hundredths)).abs() <= 100,
        "the decoded delivery is on target: {decoded}"
    );
    let decoded_peak = verification["measured"]["true_peak_dbtp_hundredths"]
        .as_i64()
        .expect("the written file has a true peak");
    assert!(
        decoded_peak <= i64::from(target.true_peak_ceiling_dbtp_hundredths),
        "the delivered true peak is under the ceiling: {decoded_peak}"
    );
    // `verify: false` still governs the video comparison only.
    assert_eq!(record["verification"], serde_json::Value::Null);

    // AU3 §6.4: the two text lines, in order, beside CC6's unchanged count.
    let lines = text.lines().collect::<Vec<_>>();
    assert_eq!(lines[0], "1 retained export job(s)", "{text}");
    assert_eq!(
        lines[1],
        format!(
            "job 1 audio lufs={decoded} true_peak={decoded_peak} lra={} target={} \
             ceiling={} technical_pass=true",
            verification["measured"]["loudness_range_lu_hundredths"]
                .as_i64()
                .map_or_else(|| "none".to_owned(), |value| value.to_string()),
            target.integrated_lufs_hundredths,
            target.true_peak_ceiling_dbtp_hundredths
        ),
        "{text}"
    );
    assert_eq!(
        lines[2],
        format!(
            "job 1 normalization gain={} passes={} reduction={} on_target=true skipped=none",
            report["applied_gain_hundredths"].as_i64().unwrap(),
            report["limiter_passes"].as_i64().unwrap(),
            report["peak_reduction_hundredths"].as_i64().unwrap()
        ),
        "{text}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&directory);
}

/// CC7 §5.2 (a) — mixed-camera interview.
///
/// `analyze_color_shot` ×2 → `plan_shot_match` → `prepare_edit_plan` →
/// `commit_edit_plan` → `get_color_qc` → `render_color_proof`. The reference
/// clip keeps **zero** effects, `saturation_percent` is proposed nowhere, and
/// the committed document equals `cc7_canonical_operations(MixedCamera)`.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc7_a_mixed_camera_match_retains_the_reference_and_lands_the_canonical_grade() {
    let reference_media = cc7_camera_source(Cc7Camera::A);
    let candidate_media = cc7_camera_source(Cc7Camera::B);
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let reference = media.probe(reference_media.path()).unwrap();
    let candidate = media.probe(candidate_media.path()).unwrap();
    let candidate_start = reference.duration.0;
    let base = cc7_two_clip_document(reference, candidate);
    let expected = cc7_with_cc1_neutral_fill(
        cc7_canonical_document(&base, &cc7_canonical_operations(Cc7Scenario::MixedCamera)),
        CC7_CANDIDATE_CLIP_ID,
    );
    let core = Core::for_test(base.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let revision = cc7_revision(&client).await;
    assert_eq!(revision, 0);

    // Both shots, read-only.
    for clip in [CC7_REFERENCE_CLIP_ID, CC7_CANDIDATE_CLIP_ID] {
        let analysis = invoke_capability(
            &client,
            "analyze_color_shot",
            json!({"expected_revision": revision, "clip_id": clip.0}),
        )
        .await;
        assert_eq!(
            analysis.is_error,
            Some(false),
            "{:?}",
            analysis.structured_content
        );
        cc7_assert_evidence_only(
            analysis.structured_content.as_ref().unwrap(),
            "analyze_color_shot",
        );
    }

    // CC7 §5.1(2): the planner fails closed on a stale snapshot.
    cc7_assert_stale_revision(
        &client,
        "plan_shot_match",
        json!({
            "expected_revision": revision + 7,
            "reference_clip_id": CC7_REFERENCE_CLIP_ID.0,
            "candidate_clip_ids": [CC7_CANDIDATE_CLIP_ID.0],
        }),
        revision,
        revision + 7,
    )
    .await;

    let self_match = invoke_capability(
        &client,
        "plan_shot_match",
        json!({
            "expected_revision": revision,
            "reference_clip_id": CC7_REFERENCE_CLIP_ID.0,
            "candidate_clip_ids": [CC7_REFERENCE_CLIP_ID.0],
        }),
    )
    .await;
    assert_eq!(self_match.is_error, Some(true));
    let self_match_body = self_match.structured_content.as_ref().unwrap();
    assert_eq!(
        self_match_body["code"], "invalid_request",
        "{self_match_body}"
    );

    // The match itself, over CC7 §2.3.3's twelve-patch achromatic chart band.
    let matched = invoke_capability(
        &client,
        "plan_shot_match",
        json!({
            "expected_revision": revision,
            "reference_clip_id": CC7_REFERENCE_CLIP_ID.0,
            "candidate_clip_ids": [CC7_CANDIDATE_CLIP_ID.0],
            "roi": cc7_scope_roi(CC7_CHART_BAND_ROI),
        }),
    )
    .await;
    assert_eq!(
        matched.is_error,
        Some(false),
        "{:?}",
        matched.structured_content
    );
    let matched = matched.structured_content.as_ref().unwrap().clone();
    cc7_assert_evidence_only(&matched, "plan_shot_match");
    assert_eq!(matched["reference_retained"], true);
    let candidates = matched["editable_operations"].as_array().unwrap();
    assert_eq!(candidates.len(), 1);
    let proposal = &candidates[0];
    assert_eq!(proposal["clip_id"], CC7_CANDIDATE_CLIP_ID.0);
    cc7_assert_evidence_only(proposal, "plan_shot_match candidate");

    assert_eq!(
        proposal["parameters"]["exposure_milli_stops"], CC7_MATCH_PROPOSAL_B.exposure_milli_stops,
        "{proposal}"
    );
    assert_eq!(
        proposal["parameters"]["temperature_percent"], CC7_MATCH_PROPOSAL_B.temperature_percent,
        "{proposal}"
    );
    assert_eq!(
        proposal["parameters"]["tint_percent"], CC7_MATCH_PROPOSAL_B.tint_percent,
        "{proposal}"
    );
    assert!(
        proposal["parameters"].get("saturation_percent").is_none(),
        "no saturation term may be proposed: {proposal}"
    );
    assert!(
        proposal["proposal_details"]
            .get("saturation_percent")
            .is_none(),
        "no saturation control may appear in proposal_details: {proposal}"
    );
    for name in [
        "exposure_milli_stops",
        "temperature_percent",
        "tint_percent",
    ] {
        assert_eq!(
            proposal["proposal_details"][name]["clamped"], false,
            "cam B is inside the planner's authority: {proposal}"
        );
    }

    // CC7 §5.1(1): planning applied nothing.
    assert_eq!(query_document(&core), base);

    cc7_prepare_commit_and_compare(
        &client,
        &core,
        revision,
        proposal["operations"].clone(),
        &expected,
    )
    .await;

    let after = query_document(&core);
    assert!(
        after.tracks[0].clips[0].effects.is_empty(),
        "the reference clip must carry zero effects"
    );
    assert_eq!(
        serde_json::to_string(&after.tracks[0].clips[0]).unwrap(),
        serde_json::to_string(&base.tracks[0].clips[0]).unwrap(),
        "the reference clip must be byte-identical to its pre-commit form"
    );
    let effects = &after.tracks[0].clips[1].effects;
    assert_eq!(effects.len(), 1);
    let effect_id = effects[0].id.0;

    // CC7 §5.1(5): the agent-visible manifest carries the same integers.
    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    assert!(
        context["clips"][0]["color_nodes"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the reference clip publishes no colour node: {context}"
    );
    let node = &context["clips"][1]["color_nodes"][0];
    assert_eq!(node["kind"], "primary_correction");
    assert_eq!(
        node["parameters"]["exposure_milli_stops"], CC7_MATCH_PROPOSAL_B.exposure_milli_stops,
        "{node}"
    );
    assert_eq!(
        node["parameters"]["temperature_percent"], CC7_MATCH_PROPOSAL_B.temperature_percent,
        "{node}"
    );
    assert_eq!(
        node["parameters"]["tint_percent"], CC7_MATCH_PROPOSAL_B.tint_percent,
        "{node}"
    );

    // CC7 §4(a)(4): the skin band on the matched candidate.
    let qc = invoke_capability(
        &client,
        "get_color_qc",
        json!({
            "timecode": candidate_start,
            "checks": ["skin"],
            "roi": cc7_qc_roi(CC7_SKIN_BAND_ROI),
        }),
    )
    .await;
    let qc_body = qc.structured_content.as_ref().unwrap();
    if qc.is_error == Some(true) {
        assert!(
            std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
                .ok()
                .as_deref()
                == Some("1"),
            "get_color_qc refused: {qc_body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to accept an \
             unavailable working proof on a machine with no usable adapter."
        );
        assert_eq!(qc_body["code"], "working_proof_unavailable");
        assert_eq!(qc_body["applied"], false);
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a working \
             proof; scenario (a)'s skin band was not measured."
        );
    } else {
        let skin = &qc_body["report"]["skin"];
        assert!(skin.is_object(), "{qc_body}");
        assert_eq!(
            skin["in_band_basis_points"], CC7_SKIN_IN_BAND_EXACT_BASIS_POINTS,
            "the matched candidate's skin band is exact: {skin}"
        );
        assert!(
            skin["mean_hue_centidegrees"].is_i64(),
            "mean_hue_centidegrees must be Some on a chromatic skin band: {skin}"
        );
        assert!(
            qc_body["exceptions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|exception| exception["code"] != "skin_region_outside_band"),
            "a skin band at 10000 raises no Info exception: {qc_body}"
        );
    }

    // CC7 §5.2 (a)'s last call: the AFTER proof of the stored node.
    let proof = invoke_capability(
        &client,
        "render_color_proof",
        json!({
            "expected_revision": revision + 1,
            "clip_id": CC7_CANDIDATE_CLIP_ID.0,
            "timecode": candidate_start,
            "effect_id": effect_id,
            "look_comparison": "after",
        }),
    )
    .await;
    let proof_body = proof.structured_content.as_ref().unwrap();
    if proof.is_error == Some(true) {
        assert!(
            std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
                .ok()
                .as_deref()
                == Some("1"),
            "render_color_proof refused: {proof_body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to \
             accept an unavailable proof on a machine with no usable adapter."
        );
        assert_eq!(proof_body["code"], "color_proof_render_failed");
        assert_eq!(proof_body["applied"], false);
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a colour \
             proof; scenario (a)'s AFTER proof was not exercised."
        );
    } else {
        cc7_assert_evidence_only(proof_body, "render_color_proof");
        assert_eq!(proof_body["look_comparison"]["effect_id"], effect_id);
        assert_eq!(proof_body["look_comparison"]["variant"], "after");
        assert_ne!(
            proof_body["hashes"]["before_rgba8_pixels_sha256"],
            proof_body["hashes"]["after_rgba8_pixels_sha256"],
            "the matched grade must change the picture: {proof_body}"
        );
    }

    // Whatever branch ran, the revision moved exactly once in this test.
    assert_eq!(cc7_revision(&client).await, revision + 1);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC7 §5.2 (b) — wrong white balance and underexposure.
///
/// `plan_shot_match` on the recoverable C1 document, then on the C2 document
/// that is beyond the planner's authority → prepare/commit (C2) →
/// `get_color_qc` with `range`, `gamut`, `tags` and `per_node`. (b1) publishes
/// **no** clamp; (b2) publishes the `temperature_percent` clamp at the
/// descriptor bound and one `delivery_range_excursion` **Warning** whose
/// per-node attribution names the primary node alone.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc7_b_wrong_balance_publishes_the_clamp_and_the_range_warning() {
    let reference_media = cc7_camera_source(Cc7Camera::A);
    let recoverable_media = cc7_camera_source(Cc7Camera::C1);
    let unrecoverable_media = cc7_camera_source(Cc7Camera::C2);
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());

    let reference = media.probe(reference_media.path()).unwrap();
    let recoverable = media.probe(recoverable_media.path()).unwrap();
    let candidate_start = reference.duration.0;
    let base = cc7_two_clip_document(reference, recoverable);
    let core = Core::for_test(base.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let revision = cc7_revision(&client).await;
    cc7_assert_stale_revision(
        &client,
        "plan_shot_match",
        json!({
            "expected_revision": revision + 3,
            "reference_clip_id": CC7_REFERENCE_CLIP_ID.0,
            "candidate_clip_ids": [CC7_CANDIDATE_CLIP_ID.0],
        }),
        revision,
        revision + 3,
    )
    .await;

    let matched = invoke_capability(
        &client,
        "plan_shot_match",
        json!({
            "expected_revision": revision,
            "reference_clip_id": CC7_REFERENCE_CLIP_ID.0,
            "candidate_clip_ids": [CC7_CANDIDATE_CLIP_ID.0],
            "roi": cc7_scope_roi(CC7_CHART_BAND_ROI),
        }),
    )
    .await;
    assert_eq!(
        matched.is_error,
        Some(false),
        "{:?}",
        matched.structured_content
    );
    let matched = matched.structured_content.as_ref().unwrap().clone();
    cc7_assert_evidence_only(&matched, "plan_shot_match");
    let recoverable_proposal = &matched["editable_operations"][0];
    let details = recoverable_proposal["proposal_details"]
        .as_object()
        .unwrap();
    assert!(
        details.contains_key("temperature_percent"),
        "the recoverable candidate must propose a temperature: {recoverable_proposal}"
    );
    let mut present = Vec::new();
    for name in [
        "exposure_milli_stops",
        "temperature_percent",
        "tint_percent",
    ] {
        if let Some(control) = details.get(name) {
            present.push(name);
            assert_eq!(
                control["clamped"], false,
                "C1 is inside the planner's authority: {control}"
            );
            assert_eq!(
                control["requested"], control["value"],
                "an unclamped control writes exactly what it requested: {control}"
            );
        }
    }
    assert!(
        !present.is_empty(),
        "the planner must propose something for C1: {recoverable_proposal}"
    );
    assert_eq!(
        recoverable_proposal["parameters"]["exposure_milli_stops"],
        CC7_MATCH_PROPOSAL_C1.exposure_milli_stops,
        "{recoverable_proposal}"
    );
    assert_eq!(
        recoverable_proposal["parameters"]["temperature_percent"],
        CC7_MATCH_PROPOSAL_C1.temperature_percent,
        "{recoverable_proposal}"
    );
    assert_eq!(CC7_MATCH_PROPOSAL_C1.tint_percent, 0);
    assert!(
        !details.contains_key("tint_percent"),
        "C1's tint rounds to zero, so the control is not proposed: {details:?}"
    );
    assert!(
        recoverable_proposal["parameters"]
            .get("tint_percent")
            .is_none(),
        "a control that is not proposed writes no parameter: {recoverable_proposal}"
    );
    assert_eq!(
        present,
        vec!["exposure_milli_stops", "temperature_percent"],
        "C1 proposes exactly two controls: {recoverable_proposal}"
    );
    const {
        assert!(!CC7_MATCH_PROPOSAL_C1.temperature_clamped);
    }
    eprintln!(
        "CC7 (b1) measured on the amended twelve-patch band: present={present:?} parameters={} details={}",
        recoverable_proposal["parameters"], recoverable_proposal["proposal_details"],
    );
    assert_eq!(query_document(&core), base);
    assert_eq!(cc7_revision(&client).await, revision);
    client.cancel().await.unwrap();
    server.shutdown();

    let reference = media.probe(reference_media.path()).unwrap();
    let unrecoverable = media.probe(unrecoverable_media.path()).unwrap();
    let base = cc7_two_clip_document(reference, unrecoverable);
    let expected = cc7_with_cc1_neutral_fill(
        cc7_canonical_document(&base, &cc7_canonical_operations(Cc7Scenario::WhiteBalance)),
        CC7_CANDIDATE_CLIP_ID,
    );
    let core = Core::for_test(base.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let revision = cc7_revision(&client).await;

    let matched = invoke_capability(
        &client,
        "plan_shot_match",
        json!({
            "expected_revision": revision,
            "reference_clip_id": CC7_REFERENCE_CLIP_ID.0,
            "candidate_clip_ids": [CC7_CANDIDATE_CLIP_ID.0],
            "roi": cc7_scope_roi(CC7_CHART_BAND_ROI),
        }),
    )
    .await;
    assert_eq!(
        matched.is_error,
        Some(false),
        "{:?}",
        matched.structured_content
    );
    let matched = matched.structured_content.as_ref().unwrap().clone();
    let proposal = &matched["editable_operations"][0];
    assert_eq!(
        proposal["parameters"]["exposure_milli_stops"], CC7_MATCH_PROPOSAL_C2.exposure_milli_stops,
        "{proposal}"
    );
    assert_eq!(
        proposal["parameters"]["temperature_percent"], CC7_MATCH_PROPOSAL_C2.temperature_percent,
        "{proposal}"
    );
    assert_eq!(
        proposal["parameters"]["tint_percent"], CC7_MATCH_PROPOSAL_C2.tint_percent,
        "{proposal}"
    );
    // CC7 §4(b)(2): the clamp is published, with its bound and the raw term.
    let temperature = &proposal["proposal_details"]["temperature_percent"];
    assert_eq!(
        temperature["clamped"], CC7_MATCH_PROPOSAL_C2.temperature_clamped,
        "{temperature}"
    );
    let (temperature_min, temperature_max) = cc7_primary_bounds("temperature_percent");
    assert_eq!(temperature["min"], temperature_min, "{temperature}");
    assert_eq!(temperature["max"], temperature_max, "{temperature}");
    assert_eq!(
        CC7_MATCH_PROPOSAL_C2.temperature_percent, temperature_max,
        "C2's published value IS the descriptor's upper bound"
    );
    let requested = CC7_MATCH_PROPOSAL_C2
        .temperature_unrounded_delta
        .expect("C2's temperature clamps from a measured raw delta");
    assert_eq!(temperature["requested"], requested, "{temperature}");
    let unrounded = temperature["unrounded_delta"]
        .as_f64()
        .unwrap_or_else(|| panic!("a clamped control publishes its raw term: {temperature}"));
    #[allow(clippy::cast_possible_truncation)]
    let rounded = unrounded.round() as i64;
    assert_eq!(
        rounded, requested,
        "the published unrounded_delta must round onto requested: {temperature}"
    );
    assert!(
        requested > temperature_max,
        "the clamp is only meaningful if the raw term left the bound: {temperature}"
    );
    assert_eq!(
        proposal["proposal_details"]["exposure_milli_stops"]["clamped"], false,
        "exposure stays inside its bound while temperature clamps: {proposal}"
    );

    assert_eq!(query_document(&core), base, "planning must apply nothing");

    cc7_prepare_commit_and_compare(
        &client,
        &core,
        revision,
        proposal["operations"].clone(),
        &expected,
    )
    .await;

    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    assert!(
        context["clips"][0]["color_nodes"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the reference clip publishes no colour node: {context}"
    );
    let node = &context["clips"][1]["color_nodes"][0];
    assert_eq!(node["kind"], "primary_correction", "{node}");
    assert_eq!(
        node["parameters"]["exposure_milli_stops"], CC7_MATCH_PROPOSAL_C2.exposure_milli_stops,
        "{node}"
    );
    assert_eq!(
        node["parameters"]["temperature_percent"], CC7_MATCH_PROPOSAL_C2.temperature_percent,
        "{node}"
    );
    assert_eq!(
        node["parameters"]["tint_percent"], CC7_MATCH_PROPOSAL_C2.tint_percent,
        "{node}"
    );
    assert_ne!(
        node["parameters"]["temperature_percent"], requested,
        "{node}"
    );

    let over_budget = invoke_capability(
        &client,
        "get_color_qc",
        json!({"timecode": candidate_start, "max_nodes": 17}),
    )
    .await;
    assert_eq!(over_budget.is_error, Some(true));
    assert_eq!(
        over_budget.structured_content.as_ref().unwrap()["code"],
        "color_qc_node_budget_exceeded"
    );

    // CC7 §4(b)(3): the compromise is visible and typed.
    let qc = invoke_capability(
        &client,
        "get_color_qc",
        json!({
            "timecode": candidate_start,
            "checks": ["range", "gamut", "tags", "per_node"],
            "max_nodes": 16,
        }),
    )
    .await;
    let qc_body = qc.structured_content.as_ref().unwrap();
    if qc.is_error == Some(true) {
        assert!(
            std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
                .ok()
                .as_deref()
                == Some("1"),
            "get_color_qc refused: {qc_body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to accept an \
             unavailable working proof on a machine with no usable adapter."
        );
        assert_eq!(qc_body["code"], "working_proof_unavailable");
        assert_eq!(qc_body["applied"], false);
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a working \
             proof; scenario (b2)'s range Warning was not measured."
        );
    } else {
        cc7_assert_evidence_only(qc_body, "get_color_qc");
        let report = &qc_body["report"];
        // A Warning is not an Error: the encode still passes technically.
        assert_eq!(report["technical_pass"], true, "{report}");
        let exceptions = qc_body["exceptions"].as_array().unwrap();
        let excursions = exceptions
            .iter()
            .filter(|exception| exception["code"] == "delivery_range_excursion")
            .collect::<Vec<_>>();
        assert_eq!(
            excursions.len(),
            1,
            "exactly one range excursion is expected: {exceptions:#?}"
        );
        assert_eq!(excursions[0]["severity"], "warning", "{:#?}", excursions[0]);
        assert_eq!(
            excursions[0]["field"], "blue.over_basis_points",
            "{:#?}",
            excursions[0]
        );
        assert_eq!(excursions[0]["allowed"], "< 10", "{:#?}", excursions[0]);
        assert_eq!(
            excursions[0]["observed"],
            CC7_C2_OVER_RANGE_BASIS_POINTS_REPORTED.to_string(),
            "{:#?}",
            excursions[0]
        );
        // CC7 §4(b)(3), A16: the excursion is on the blue channel alone.
        assert_eq!(
            report["range"]["blue"]["over_pixel_count"], CC7_C2_OVER_RANGE_PIXELS_REPORTED,
            "{report}"
        );
        assert_eq!(report["range"]["red"]["over_pixel_count"], 0, "{report}");
        assert_eq!(report["range"]["green"]["over_pixel_count"], 0, "{report}");
        assert!(
            report["range"]["blue"]["maximum_over_excursion_millionths"]
                .as_i64()
                .unwrap_or_else(|| panic!("the range report publishes a depth: {report}"))
                > 0,
            "{report}"
        );
        assert_eq!(
            report["range"]["red"]["maximum_over_excursion_millionths"], 0,
            "{report}"
        );
        assert_eq!(
            report["range"]["green"]["maximum_over_excursion_millionths"], 0,
            "{report}"
        );
        // CC6's `qc_per_node_truncated` Info must be absent at 16 nodes.
        assert!(
            exceptions
                .iter()
                .all(|exception| exception["code"] != "qc_per_node_truncated"),
            "{exceptions:#?}"
        );
        // CC7 §4(b)(3): per-node attribution names the primary alone.
        let nodes = &report["nodes"];
        assert_eq!(nodes["attribution"], "node_removed", "{nodes}");
        assert_eq!(nodes["truncated"], false, "{nodes}");
        let contributions = nodes["nodes"].as_array().unwrap();
        assert_eq!(contributions.len(), 1, "{nodes}");
        assert_eq!(contributions[0]["node_kind"], "primary_correction");
        assert_eq!(contributions[0]["clip"], CC7_CANDIDATE_CLIP_ID.0);
        assert_eq!(contributions[0]["gamut_basis_points_delta"], 0, "{nodes}");
        assert!(
            contributions[0]["range_basis_points_delta"]
                .as_i64()
                .unwrap()
                > 0,
            "the primary node is the sole cause of the excursion: {nodes}"
        );
        eprintln!(
            "CC7 (b2) measured: blue.over_basis_points={} over_pixel_count={} \
             maximum_over_excursion_millionths={} red.over_pixel_count={} \
             green.over_pixel_count={} range_basis_points_delta={}",
            report["range"]["blue"]["over_basis_points"],
            report["range"]["blue"]["over_pixel_count"],
            report["range"]["blue"]["maximum_over_excursion_millionths"],
            report["range"]["red"]["over_pixel_count"],
            report["range"]["green"]["over_pixel_count"],
            contributions[0]["range_basis_points_delta"],
        );
    }

    assert_eq!(cc7_revision(&client).await, revision + 1);
    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC7 §5.2 (c) — log-like input normalised by an imported technical LUT.
///
/// The server carries the project session's saved-project-path handle, exactly
/// as `cc4_branch_server_with_the_project_path_handle_resolves_imported_availability`
/// (`:1351`) does, because `import_lut_asset` reports `project_not_saved`
/// without one (`server.rs:352`). Script: `analyze_color_shot` →
/// `import_lut_asset` → `list_look_assets` → `plan_technical_lut` →
/// prepare/commit → `get_color_qc` → `render_color_proof`.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc7_c_log_like_input_is_normalised_by_an_imported_technical_lut() {
    let directory = std::env::temp_dir().join(format!(
        "kinewright-cc7-c-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let project = directory.join("log-like.kinewright");
    let cube = write_log_like_inverse_cube(&directory, CC7_LOG_CUBE_SIZE);
    let cube_bytes = std::fs::read(&cube).unwrap();
    let asset_record = kinewright_core::cc7_scenarios::cc7_log_lut_asset(
        &kinewright_media::sha256_bytes(&cube_bytes),
        cube_bytes.len() as u64,
        &cube.display().to_string(),
    );

    let generated = cc7_log_source();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let carrier = media.probe(generated.path()).unwrap();
    let base = single_clip_document(carrier);
    let expected = cc7_canonical_document(
        &base,
        &cc7_lut_backed_canonical_operations(Cc7Scenario::LogLike, asset_record),
    );
    let core = Core::for_test(base.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let approvals = cc7_approve_confirmations(server.confirmations(), "import_lut_asset");
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let revision = cc7_revision(&client).await;
    assert_eq!(revision, 0);

    let analysis = invoke_capability(
        &client,
        "analyze_color_shot",
        json!({"expected_revision": revision, "clip_id": CC7_SINGLE_CLIP_ID.0}),
    )
    .await;
    assert_eq!(
        analysis.is_error,
        Some(false),
        "{:?}",
        analysis.structured_content
    );
    let analysis = analysis.structured_content.as_ref().unwrap();
    cc7_assert_evidence_only(analysis, "analyze_color_shot");
    let luma = &analysis["shot"]["scope_statistics"]["luma"];
    let first_percentile = luma["first_percentile"].as_i64().unwrap();
    let ninety_ninth = luma["ninety_ninth_percentile"].as_i64().unwrap();
    eprintln!(
        "CC7 (c) measured carrier luma percentiles (16-bit): p1={first_percentile} p99={ninety_ninth}"
    );
    assert!(
        first_percentile >= CC7_LOG_FIRST_PERCENTILE_MIN_CODE16,
        "the carrier's shadows must sit off the floor: {first_percentile}"
    );
    assert!(
        ninety_ninth <= CC7_LOG_P99_MAX_CODE16,
        "the carrier's highlights must sit off the ceiling: {ninety_ninth}"
    );

    // CC7 §4(c)(5): the import needs a saved project, and says so.
    let unsaved = invoke_capability(
        &client,
        "import_lut_asset",
        json!({"expected_revision": revision, "path": cube.display().to_string()}),
    )
    .await;
    assert_eq!(unsaved.is_error, Some(true));
    assert_eq!(
        unsaved.structured_content.as_ref().unwrap()["code"],
        "project_not_saved"
    );
    assert_eq!(
        query_document(&core),
        base,
        "a refused import changes nothing"
    );

    // The saved-project handle, shared exactly as the session publishes it.
    server.set_project_path(Some(project.clone()));
    let imported = invoke_capability(
        &client,
        "import_lut_asset",
        json!({"expected_revision": revision, "path": cube.display().to_string()}),
    )
    .await;
    assert_eq!(
        imported.is_error,
        Some(false),
        "{:?}",
        imported.structured_content
    );
    let imported = imported.structured_content.as_ref().unwrap().clone();
    assert_eq!(imported["reused_existing_asset"], false);
    let lut_asset_id = imported["lut_asset"]["lut_asset_id"].as_u64().unwrap();
    assert_eq!(lut_asset_id, CC7_LUT_ASSET_ID.0);
    assert_eq!(imported["lut_asset"]["size"], CC7_LOG_CUBE_SIZE);
    let after_import = cc7_revision(&client).await;
    assert_eq!(after_import, revision + 1);

    let listed = invoke_capability(&client, "list_look_assets", json!({})).await;
    let listed = listed.structured_content.as_ref().unwrap();
    assert_eq!(listed["store_root_known"], true);
    assert_eq!(listed["assets"][0]["availability"]["kind"], "verified");
    assert_eq!(
        listed["assets"][0]["sha256"],
        kinewright_media::sha256_bytes(&cube_bytes)
    );

    // CC7 §5.5: an unregistered asset id is the typed look refusal.
    let missing = invoke_capability(
        &client,
        "plan_technical_lut",
        json!({
            "expected_revision": after_import,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "lut_asset_id": lut_asset_id + 98,
        }),
    )
    .await;
    assert_eq!(missing.is_error, Some(true));
    assert_eq!(
        missing.structured_content.as_ref().unwrap()["code"],
        "missing_lut_asset"
    );

    cc7_assert_stale_revision_prose(
        &client,
        &core,
        "plan_technical_lut",
        json!({
            "expected_revision": after_import + 5,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "lut_asset_id": lut_asset_id,
        }),
        after_import,
        after_import + 5,
    )
    .await;

    let plan = invoke_capability(
        &client,
        "plan_technical_lut",
        json!({
            "expected_revision": after_import,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "lut_asset_id": lut_asset_id,
            "input_encoding_token": 0,
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{:?}", plan.structured_content);
    let plan = plan.structured_content.as_ref().unwrap().clone();
    cc7_assert_evidence_only(&plan, "plan_technical_lut");
    assert_eq!(plan["kind"], "technical_lut");
    assert_eq!(plan["color_stage"], "input");
    assert_eq!(plan["insert_index"], 0);
    assert_eq!(plan["created_new_node"], true);
    let effect_id = plan["target_effect_id"].as_u64().unwrap();
    assert!(
        query_document(&core).tracks[0].clips[0].effects.is_empty(),
        "planning must not apply anything"
    );

    cc7_prepare_commit_and_compare(
        &client,
        &core,
        after_import,
        plan["operations"].clone(),
        &expected,
    )
    .await;

    // CC7 §4(c)(4): node order, on the agent-visible manifest.
    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    let nodes = context["clips"][0]["color_nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0]["kind"], "technical_lut");
    assert_eq!(nodes[0]["color_stage"], "input");
    assert_eq!(nodes[0]["stage_index"], 0);
    assert_eq!(nodes[0]["lut_asset_id"], lut_asset_id);
    assert_eq!(nodes[0]["input_encoding"], "display709");
    assert_eq!(nodes[0]["mix_basis_points"], CC7_LOOK_MIX_BASIS_POINTS);
    assert!(
        nodes
            .iter()
            .all(|node| node["color_stage"] != "correction" && node["color_stage"] != "look"),
        "(c) commits one input-stage node and nothing else: {nodes:#?}"
    );

    let qc = invoke_capability(&client, "get_color_qc", json!({"timecode": 0})).await;
    let qc_body = qc.structured_content.as_ref().unwrap();
    assert_eq!(qc.is_error, Some(true), "{qc_body}");
    assert_eq!(qc_body["code"], "working_proof_unavailable", "{qc_body}");
    assert_eq!(qc_body["applied"], false, "{qc_body}");
    assert_eq!(qc_body["evidence_only"], true, "{qc_body}");
    assert_eq!(qc_body["details"]["field"], "working_proof", "{qc_body}");
    assert!(
        qc_body["details"]["observed"]
            .as_str()
            .is_some_and(|observed| observed.contains("missing_lut_asset")),
        "the refusal names the unpublished asset, not a GPU adapter: {qc_body}"
    );

    let proof = invoke_capability(
        &client,
        "render_color_proof",
        json!({
            "expected_revision": after_import + 1,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "timecode": 0,
            "effect_id": effect_id,
            "look_comparison": "after",
        }),
    )
    .await;
    let proof_body = proof.structured_content.as_ref().unwrap();
    assert_eq!(proof.is_error, Some(true), "{proof_body}");
    assert_eq!(proof_body["code"], "missing_lut_asset", "{proof_body}");
    assert_eq!(proof_body["details"]["lut_asset_id"], lut_asset_id);
    assert_eq!(proof_body["details"]["effect_id"], effect_id);
    assert_eq!(proof_body["details"]["stage"], "after");
    assert_eq!(
        proof_body["details"]["lut_sha256"],
        kinewright_media::sha256_bytes(&cube_bytes)
    );

    assert_eq!(cc7_revision(&client).await, after_import + 1);
    approvals.assert_approved_and_stop("import_lut_asset");
    client.cancel().await.unwrap();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&directory);
}

/// CC7 §5.2 (d) — product and skin.
///
/// `plan_secondary_correction` derives the qualifier from the `product_red`
/// patch, `plan_primary_correction` writes the `saturation_percent = 40` the
/// secondary planner has no field for (errata D-E4), and the committed node is
/// `cc7_canonical_operations(ProductAndSkin)` exactly. `inspect_grade_matte`
/// then measures `covered == full == 192`, `partial == 0`, and the skin band's
/// hue is unchanged by the grade.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc7_d_product_qualifier_selects_its_patch_and_leaves_skin_alone() {
    let generated = cc7_camera_source(Cc7Camera::A);
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let base = single_clip_document(asset);
    let expected = cc7_canonical_document(
        &base,
        &cc7_canonical_operations(Cc7Scenario::ProductAndSkin),
    );
    let core = Core::for_test(base.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let revision = cc7_revision(&client).await;
    assert_eq!(revision, 0);

    let skin_before = invoke_capability(
        &client,
        "get_color_qc",
        json!({
            "timecode": 0,
            "checks": ["skin"],
            "roi": cc7_qc_roi(CC7_SKIN_BAND_ROI),
        }),
    )
    .await;
    let skin_before_body = skin_before.structured_content.as_ref().unwrap().clone();
    let gpu_may_skip = std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
        .ok()
        .as_deref()
        == Some("1");
    if skin_before.is_error == Some(true) {
        assert!(
            gpu_may_skip,
            "get_color_qc refused: {skin_before_body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to \
             accept an unavailable working proof on a machine with no usable adapter."
        );
        assert_eq!(skin_before_body["code"], "working_proof_unavailable");
        assert_eq!(skin_before_body["applied"], false, "{skin_before_body}");
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a working \
             proof; scenario (d)'s skin hue was not measured."
        );
    }

    // CC7 §5.5: a technical input transform carries no matte.
    let technical = invoke_capability(
        &client,
        "plan_secondary_correction",
        json!({
            "expected_revision": revision,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "node_kind": "technical_lut",
            "sample_roi": cc7_scope_roi(CC7_PRODUCT_RED_ROI),
            "derive_qualifier_from_sample": true,
        }),
    )
    .await;
    assert_eq!(technical.is_error, Some(true));
    assert_eq!(
        technical.structured_content.as_ref().unwrap()["code"],
        "matte_unsupported_node_kind"
    );

    // CC7 §5.5: a skin check needs a region, and is refused before any render.
    let unscoped = invoke_capability(
        &client,
        "get_color_qc",
        json!({"timecode": 0, "checks": ["skin"]}),
    )
    .await;
    assert_eq!(unscoped.is_error, Some(true));
    assert_eq!(
        unscoped.structured_content.as_ref().unwrap()["code"],
        "color_qc_region_required"
    );

    cc7_assert_stale_revision_prose(
        &client,
        &core,
        "plan_secondary_correction",
        json!({
            "expected_revision": revision + 4,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "node_kind": "primary_correction",
            "sample_roi": cc7_scope_roi(CC7_PRODUCT_RED_ROI),
            "derive_qualifier_from_sample": true,
        }),
        revision,
        revision + 4,
    )
    .await;

    let plan = invoke_capability(
        &client,
        "plan_secondary_correction",
        json!({
            "expected_revision": revision,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "node_kind": "primary_correction",
            "sample_roi": cc7_scope_roi(CC7_PRODUCT_RED_ROI),
            "derive_qualifier_from_sample": true,
            "timecode": 0,
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{:?}", plan.structured_content);
    let plan = plan.structured_content.as_ref().unwrap().clone();
    cc7_assert_evidence_only(&plan, "plan_secondary_correction");
    assert_eq!(plan["kind"], "primary_correction");
    assert_eq!(plan["created_new_node"], true);
    let effect_id = plan["target_effect_id"].as_u64().unwrap();
    assert!(
        query_document(&core).tracks[0].clips[0].effects.is_empty(),
        "planning must not apply anything"
    );

    let prepared = prepare_plan(&client, revision, plan["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    assert_eq!(
        client
            .call_tool(commit_request(revision, &prepared))
            .await
            .unwrap()
            .is_error,
        Some(false)
    );
    assert_eq!(cc7_revision(&client).await, revision + 1);

    let grade = invoke_capability(
        &client,
        "plan_primary_correction",
        json!({
            "expected_revision": revision + 1,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "parameters": {"saturation_percent": CC7_SECONDARY_SATURATION_PERCENT},
        }),
    )
    .await;
    assert_eq!(
        grade.is_error,
        Some(false),
        "{:?}",
        grade.structured_content
    );
    let grade = grade.structured_content.as_ref().unwrap().clone();
    assert_eq!(grade["applied"], false);
    assert_eq!(
        grade["target_effect_id"].as_u64().unwrap(),
        effect_id,
        "the grade must land on the matted node, not on a second one"
    );

    cc7_prepare_commit_and_compare(
        &client,
        &core,
        revision + 1,
        grade["operations"].clone(),
        &expected,
    )
    .await;

    // CC7 §5.1(5): the manifest publishes the same qualifier integers.
    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    let node = &context["clips"][0]["color_nodes"][0];
    assert_eq!(node["kind"], "primary_correction");
    assert_eq!(node["matte"]["enabled"], true);
    assert_eq!(node["matte"]["qualifier"]["enabled"], true);
    assert_eq!(node["matte"]["window_count"], 0);
    assert_eq!(
        node["parameters"]["saturation_percent"],
        CC7_SECONDARY_SATURATION_PERCENT
    );

    // CC7 §4(d)(1): the qualifier covers exactly its patch.
    let inspect = invoke_capability(
        &client,
        "inspect_grade_matte",
        json!({
            "expected_revision": revision + 2,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "effect_id": effect_id,
            "timecode": 0,
        }),
    )
    .await;
    let inspect_body = inspect.structured_content.as_ref().unwrap();
    if inspect.is_error == Some(true) {
        assert!(
            gpu_may_skip,
            "inspect_grade_matte refused: {inspect_body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to \
             accept an unavailable matte proof on a machine with no usable adapter."
        );
        assert_eq!(inspect_body["code"], "matte_proof_unavailable");
        assert_eq!(inspect_body["applied"], false);
        assert_eq!(inspect_body["details"]["observed"]["has_matte"], true);
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a matte proof; \
             scenario (d)'s containment was not measured."
        );
    } else {
        let statistics = &inspect_body["statistics"];
        eprintln!(
            "CC7 (d) measured: covered={} full={} partial={} covered_basis_points={}",
            statistics["covered_pixel_count"],
            statistics["full_pixel_count"],
            statistics["partial_pixel_count"],
            statistics["covered_basis_points"],
        );
        assert_eq!(
            statistics["covered_pixel_count"], CC7_PRODUCT_PATCH_PIXEL_COUNT,
            "{statistics}"
        );
        assert_eq!(
            statistics["full_pixel_count"], CC7_PRODUCT_PATCH_PIXEL_COUNT,
            "{statistics}"
        );
        assert_eq!(statistics["partial_pixel_count"], 0, "{statistics}");
    }

    // CC7 §4(d)(3): the skin band's hue is untouched by the product grade.
    let skin_after = invoke_capability(
        &client,
        "get_color_qc",
        json!({
            "timecode": 0,
            "checks": ["skin"],
            "roi": cc7_qc_roi(CC7_SKIN_BAND_ROI),
        }),
    )
    .await;
    let skin_after_body = skin_after.structured_content.as_ref().unwrap();
    if skin_after.is_error == Some(true) {
        assert!(
            gpu_may_skip,
            "get_color_qc refused: {skin_after_body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to \
             accept an unavailable working proof on a machine with no usable adapter."
        );
        assert_eq!(skin_after_body["code"], "working_proof_unavailable");
        assert_eq!(skin_after_body["applied"], false, "{skin_after_body}");
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a working \
             proof; scenario (d)'s post-grade skin band was not measured."
        );
    } else {
        let before = &skin_before_body["report"]["skin"];
        let after = &skin_after_body["report"]["skin"];
        assert!(
            before["mean_hue_centidegrees"].is_i64(),
            "mean_hue_centidegrees must be Some on both sides: {before}"
        );
        assert!(
            after["mean_hue_centidegrees"].is_i64(),
            "mean_hue_centidegrees must be Some on both sides: {after}"
        );
        assert_eq!(
            before["mean_hue_centidegrees"], after["mean_hue_centidegrees"],
            "the product qualifier must not move the skin hue"
        );
        assert_eq!(
            before["in_band_basis_points"], CC7_SKIN_IN_BAND_EXACT_BASIS_POINTS,
            "{before}"
        );
        assert_eq!(
            after["in_band_basis_points"], CC7_SKIN_IN_BAND_EXACT_BASIS_POINTS,
            "{after}"
        );
        eprintln!(
            "CC7 (d) skin: hue={} in_band={} considered={} excluded_achromatic={}",
            after["mean_hue_centidegrees"],
            after["in_band_basis_points"],
            after["considered_pixel_count"],
            after["excluded_achromatic_pixel_count"],
        );
    }

    assert_eq!(cc7_revision(&client).await, revision + 2);
    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC7 §5.2 (e) — creative look.
///
/// `plan_creative_look` binds the built-in `warm` asset at its neutral mix →
/// prepare/commit → `render_color_proof` in all three variants → `get_color_qc`
/// on the `deep_shadow` patch → `list_look_assets` across a Save-As
/// relocation. `bypass_matches_absent` is `true` and `bypass_not_lossless` is
/// asserted **absent**.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc7_e_creative_look_bypass_matches_absent_and_reports_its_gamut() {
    let directory = std::env::temp_dir().join(format!("kinewright-cc7-e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let project = directory.join("look.kinewright");
    let relocated = directory.join("look-saved-as.kinewright");
    let cube = write_log_like_inverse_cube(&directory, CC7_LOG_CUBE_SIZE);
    let cube_sha = kinewright_media::sha256_bytes(&std::fs::read(&cube).unwrap());

    let generated = cc7_camera_source(Cc7Camera::A);
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let warm = kinewright_media::BuiltinLook::Warm;
    let mut base = single_clip_document(asset);
    base.lut_assets = vec![warm.to_lut_asset(CC7_LUT_ASSET_ID)];
    base.validate().expect("the CC7 (e) base document is valid");
    let expected =
        cc7_canonical_document(&base, &cc7_canonical_operations(Cc7Scenario::CreativeLook));

    let core = Core::for_test(base.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    server.set_project_path(Some(project.clone()));
    let approvals = cc7_approve_confirmations(server.confirmations(), "import_lut_asset");
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let revision = cc7_revision(&client).await;
    assert_eq!(revision, 0);

    cc7_assert_stale_revision_prose(
        &client,
        &core,
        "plan_creative_look",
        json!({
            "expected_revision": revision + 6,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "lut_asset_id": CC7_LUT_ASSET_ID.0,
        }),
        revision,
        revision + 6,
    )
    .await;

    let plan = invoke_capability(
        &client,
        "plan_creative_look",
        json!({
            "expected_revision": revision,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "lut_asset_id": CC7_LUT_ASSET_ID.0,
            "mix_basis_points": CC7_LOOK_MIX_BASIS_POINTS,
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{:?}", plan.structured_content);
    let plan = plan.structured_content.as_ref().unwrap().clone();
    cc7_assert_evidence_only(&plan, "plan_creative_look");
    assert_eq!(plan["kind"], "creative_look");
    assert_eq!(plan["color_stage"], "look");
    assert_eq!(plan["lut_asset"]["sha256"], warm.pinned_sha256());
    let effect_id = plan["target_effect_id"].as_u64().unwrap();
    assert!(
        query_document(&core).tracks[0].clips[0].effects.is_empty(),
        "planning must not apply anything"
    );

    cc7_prepare_commit_and_compare(
        &client,
        &core,
        revision,
        plan["operations"].clone(),
        &expected,
    )
    .await;
    let after_commit = revision + 1;

    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    let nodes = context["clips"][0]["color_nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 1, "{context}");
    let node = &nodes[0];
    assert_eq!(node["kind"], "creative_look", "{node}");
    assert_eq!(node["color_stage"], "look", "{node}");
    assert_eq!(node["lut_asset_id"], CC7_LUT_ASSET_ID.0, "{node}");
    assert_eq!(node["lut_sha256"], warm.pinned_sha256(), "{node}");
    assert_eq!(
        node["mix_basis_points"], CC7_LOOK_MIX_BASIS_POINTS,
        "{node}"
    );
    assert!(
        !query_document(&core).tracks[0].clips[0].effects[0]
            .parameters
            .contains_key("mix_basis_points"),
        "the neutral mix is resolved, never stored"
    );

    // CC7 §5.5: `look_comparison` without an `effect_id` is typed.
    let unbound = invoke_capability(
        &client,
        "render_color_proof",
        json!({
            "expected_revision": after_commit,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "timecode": 0,
            "look_comparison": "bypass",
        }),
    )
    .await;
    assert_eq!(unbound.is_error, Some(true));
    assert_eq!(
        unbound.structured_content.as_ref().unwrap()["code"],
        "look_comparison_requires_effect_id"
    );

    // CC7 §4(e)(1): before, after, bypass.
    let mut bypass_seen = false;
    for variant in ["before", "after", "bypass"] {
        let proof = invoke_capability(
            &client,
            "render_color_proof",
            json!({
                "expected_revision": after_commit,
                "clip_id": CC7_SINGLE_CLIP_ID.0,
                "timecode": 0,
                "effect_id": effect_id,
                "look_comparison": variant,
            }),
        )
        .await;
        let body = proof.structured_content.as_ref().unwrap();
        if proof.is_error == Some(true) {
            assert!(
                std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
                    .ok()
                    .as_deref()
                    == Some("1"),
                "render_color_proof refused: {body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to \
                 accept an unavailable proof on a machine with no usable adapter."
            );
            assert_eq!(body["code"], "color_proof_render_failed");
            assert_eq!(body["applied"], false);
            eprintln!(
                "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a colour \
                 proof; scenario (e)'s {variant} cell was not exercised."
            );
            continue;
        }
        assert_eq!(
            body["code"],
            json!(null),
            "a successful proof publishes no refusal code: {body}"
        );
        cc7_assert_evidence_only(body, "render_color_proof");
        assert_eq!(body["look_comparison"]["variant"], variant, "{body}");
        assert_eq!(
            body["look_comparison"]["before_variant"], "absent",
            "{body}"
        );
        if variant == "bypass" {
            bypass_seen = true;
            assert_eq!(
                body["look_comparison"]["bypass_matches_absent"], true,
                "{body}"
            );
            assert_eq!(
                body["hashes"]["before_rgba8_pixels_sha256"],
                body["hashes"]["after_rgba8_pixels_sha256"],
                "a bypassed node is the byte-identical twin of an absent one: {body}"
            );
        } else {
            assert_eq!(
                body["look_comparison"]["bypass_matches_absent"],
                json!(null),
                "only the bypass cell publishes the claim: {body}"
            );
            if variant == "after" {
                assert_ne!(
                    body["hashes"]["before_rgba8_pixels_sha256"],
                    body["hashes"]["after_rgba8_pixels_sha256"],
                    "the warm look must change the picture: {body}"
                );
            }
        }
    }

    // CC7 §4(e)(2): the gamut excursion, exactly where it is analytic.
    let qc = invoke_capability(
        &client,
        "get_color_qc",
        json!({
            "timecode": 0,
            "checks": ["gamut", "range"],
            "roi": cc7_qc_roi(CC7_DEEP_SHADOW_ROI),
        }),
    )
    .await;
    let qc_body = qc.structured_content.as_ref().unwrap();
    if qc.is_error == Some(true) {
        assert!(
            std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
                .ok()
                .as_deref()
                == Some("1"),
            "get_color_qc refused: {qc_body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to accept an \
             unavailable working proof on a machine with no usable adapter."
        );
        assert_eq!(qc_body["code"], "working_proof_unavailable");
        assert_eq!(qc_body["applied"], false, "{qc_body}");
        eprintln!(
            "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a working \
             proof; scenario (e)'s gamut count was not measured."
        );
    } else {
        assert!(
            bypass_seen,
            "the bypass cell must have rendered wherever the QC did"
        );
        let report = &qc_body["report"];
        assert_eq!(report["technical_pass"], true, "{report}");
        assert_eq!(
            report["region"]["region_pixel_count"],
            CC7_DEEP_SHADOW_RECT.pixels(),
            "the deep_shadow ROI must resolve to its own pixel rect: {report}"
        );
        assert_eq!(
            report["gamut"]["out_of_gamut_pixel_count"], CC7_LOOK_DEEP_SHADOW_OUT_OF_GAMUT_PIXELS,
            "{report}"
        );
        let excursions = qc_body["exceptions"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|exception| exception["code"] == "delivery_gamut_excursion")
            .collect::<Vec<_>>();
        assert_eq!(excursions.len(), 1, "{:#?}", qc_body["exceptions"]);
        assert_eq!(excursions[0]["severity"], "warning", "{:#?}", excursions[0]);
        eprintln!(
            "CC7 (e) measured on deep_shadow: out_of_gamut={} basis_points={} below_black={} \
             minimum_linear_millionths={}",
            report["gamut"]["out_of_gamut_pixel_count"],
            report["gamut"]["out_of_gamut_basis_points"],
            report["gamut"]["below_black_pixel_count"],
            report["gamut"]["minimum_linear_millionths"],
        );
    }

    let imported = invoke_capability(
        &client,
        "import_lut_asset",
        json!({"expected_revision": after_commit, "path": cube.display().to_string()}),
    )
    .await;
    assert_eq!(
        imported.is_error,
        Some(false),
        "{:?}",
        imported.structured_content
    );
    let imported_id = imported.structured_content.as_ref().unwrap()["lut_asset"]["lut_asset_id"]
        .as_u64()
        .unwrap();
    let availability = |listed: &serde_json::Value, id: u64| -> serde_json::Value {
        listed["assets"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["lut_asset_id"] == id)
            .expect("the imported asset is listed")
            .clone()
    };
    let listed = invoke_capability(&client, "list_look_assets", json!({})).await;
    let listed = listed.structured_content.as_ref().unwrap().clone();
    assert_eq!(
        availability(&listed, imported_id)["availability"]["kind"],
        "verified"
    );
    assert_eq!(availability(&listed, imported_id)["sha256"], cube_sha);

    server.set_project_path(Some(relocated.clone()));
    let unrelocated = invoke_capability(&client, "list_look_assets", json!({})).await;
    let unrelocated = unrelocated.structured_content.as_ref().unwrap().clone();
    assert_ne!(
        availability(&unrelocated, imported_id)["availability"]["kind"],
        "verified",
        "a bare relocation cannot report verified: {unrelocated}"
    );

    let store_root = directory.join("look.kinewright-assets");
    let relocated_root = directory.join("look-saved-as.kinewright-assets");
    cc7_copy_directory(&store_root, &relocated_root);
    let saved_as = invoke_capability(&client, "list_look_assets", json!({})).await;
    let saved_as = saved_as.structured_content.as_ref().unwrap().clone();
    assert_eq!(saved_as["store_root_known"], true);
    assert_eq!(
        availability(&saved_as, imported_id)["availability"]["kind"],
        "verified",
        "{saved_as}"
    );
    assert_eq!(availability(&saved_as, imported_id)["sha256"], cube_sha);

    approvals.assert_approved_and_stop("import_lut_asset");
    client.cancel().await.unwrap();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&directory);
}

/// Copy a LUT store directory wholesale, which is what Save As does to the
/// project's `<stem>.kinewright-assets` root (CC4 §2.2).
fn cc7_copy_directory(from: &std::path::Path, to: &std::path::Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            cc7_copy_directory(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

/// CC7 §5.2 (f) — tracked secondary.
///
/// `plan_secondary_correction` seeds the window on frame 0's square →
/// `plan_primary_correction` writes the grade → `track_matte_window` over
/// `0..48` at `step_frames 5` drops **exactly** the occluded sample 47 →
/// prepare/commit → `inspect_grade_matte` at five sampled frames → the (f2)
/// two-sample range refuses `tracking_confidence_too_low`.
///
/// Every gate reads `observations[]`, never `curves` (A17): the smoothed
/// curve's final keyframe carries the tool's published `known_systematic_lag`.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn cc7_f_tracked_secondary_drops_only_the_occluded_samples() {
    let generated = cc7_tracked_source();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let base = single_clip_document(asset);
    let expected = cc7_canonical_document(
        &base,
        &cc7_canonical_operations(Cc7Scenario::TrackedSecondary),
    );
    let core = Core::for_test(base.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let revision = cc7_revision(&client).await;
    assert_eq!(revision, 0);

    let plan = invoke_capability(
        &client,
        "plan_secondary_correction",
        json!({
            "expected_revision": revision,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "node_kind": "primary_correction",
            "windows": [{
                "center_x": CC7_TRACK_SEEDED_WINDOW_CENTRE_BASIS_POINTS[0],
                "center_y": CC7_TRACK_SEEDED_WINDOW_CENTRE_BASIS_POINTS[1],
                "half_width": CC7_TRACK_SEEDED_WINDOW_HALF_WIDTH_BASIS_POINTS,
                "half_height": CC7_TRACK_SEEDED_WINDOW_HALF_HEIGHT_BASIS_POINTS,
            }],
            "timecode": 0,
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{:?}", plan.structured_content);
    let plan = plan.structured_content.as_ref().unwrap().clone();
    cc7_assert_evidence_only(&plan, "plan_secondary_correction");
    let effect_id = plan["target_effect_id"].as_u64().unwrap();
    // CC7 §5.1(1), R2 minor 9: planning applied nothing on the (f) leg either.
    assert_eq!(
        query_document(&core),
        base,
        "planning must apply nothing to the (f) document"
    );
    let prepared = prepare_plan(&client, revision, plan["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    assert_eq!(
        client
            .call_tool(commit_request(revision, &prepared))
            .await
            .unwrap()
            .is_error,
        Some(false)
    );
    assert_eq!(cc7_revision(&client).await, revision + 1);

    let grade = invoke_capability(
        &client,
        "plan_primary_correction",
        json!({
            "expected_revision": revision + 1,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "parameters": {"saturation_percent": CC7_SECONDARY_SATURATION_PERCENT},
        }),
    )
    .await;
    assert_eq!(
        grade.is_error,
        Some(false),
        "{:?}",
        grade.structured_content
    );
    let grade = grade.structured_content.as_ref().unwrap().clone();
    assert_eq!(grade["target_effect_id"].as_u64().unwrap(), effect_id);
    let prepared = prepare_plan(&client, revision + 1, grade["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    assert_eq!(
        client
            .call_tool(commit_request(revision + 1, &prepared))
            .await
            .unwrap()
            .is_error,
        Some(false)
    );
    let tracked_revision = revision + 2;
    assert_eq!(cc7_revision(&client).await, tracked_revision);
    let graded = query_document(&core);

    // CC7 §5.5: a window index past the node's one active window is typed.
    let out_of_range = invoke_capability(
        &client,
        "track_matte_window",
        json!({
            "expected_revision": tracked_revision,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "effect_id": effect_id,
            "window_index": 4,
        }),
    )
    .await;
    assert_eq!(out_of_range.is_error, Some(true));
    assert_eq!(
        out_of_range.structured_content.as_ref().unwrap()["code"],
        "matte_window_index_out_of_range"
    );

    cc7_assert_stale_revision_prose(
        &client,
        &core,
        "track_matte_window",
        json!({
            "expected_revision": tracked_revision + 8,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "effect_id": effect_id,
            "window_index": 0,
        }),
        tracked_revision,
        tracked_revision + 8,
    )
    .await;

    let track_arguments = |floor: i64, step: i64| {
        json!({
            "expected_revision": tracked_revision,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "effect_id": effect_id,
            "window_index": 0,
            "start_local_frame": CC7_TRACK_RANGE_START_LOCAL_FRAME,
            "end_local_frame": CC7_TRACK_RANGE_END_LOCAL_FRAME,
            "step_frames": step,
            "search_radius_percent": CC7_TRACK_SEARCH_RADIUS_PERCENT,
            "max_width": CC7_TRACK_MAX_WIDTH,
            "minimum_confidence_basis_points": floor,
        })
    };

    // CC7 §4(f)(1): the floor drops exactly the occluded sample.
    let tracked = invoke_capability(
        &client,
        "track_matte_window",
        track_arguments(CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS, CC7_TRACK_STEP_FRAMES),
    )
    .await;
    let tracked_body = tracked.structured_content.as_ref().unwrap().clone();
    assert_eq!(tracked.is_error, Some(false), "{tracked_body}");
    assert_eq!(tracked_body["applied"], false, "{tracked_body}");
    assert_eq!(
        tracked_body["minimum_confidence_basis_points"],
        CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS
    );
    assert_eq!(
        query_document(&core),
        graded,
        "track_matte_window must apply nothing"
    );

    let low = tracked_body["low_confidence_samples"].as_array().unwrap();
    let low_frames = low
        .iter()
        .map(|sample| sample["local_frame"].as_i64().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        low_frames,
        CC7_TRACK_EXPECTED_LOW_CONFIDENCE_FRAMES.to_vec(),
        "only the occluded sample may drop: {tracked_body}"
    );

    let observations = tracked_body["observations"].as_array().unwrap();
    let observed_frames = observations
        .iter()
        .map(|sample| sample["local_frame"].as_i64().unwrap())
        .collect::<Vec<_>>();
    let sample_frames = cc7_tracking_sample_frames();
    let surviving = sample_frames
        .iter()
        .copied()
        .filter(|frame| !CC7_TRACK_EXPECTED_LOW_CONFIDENCE_FRAMES.contains(frame))
        .collect::<Vec<_>>();
    assert_eq!(
        observed_frames, surviving,
        "the tool's even-distribution rule gives CC7_TRACK_SAMPLE_FRAMES: {tracked_body}"
    );

    assert_eq!(
        sample_frames.len(),
        CC7_TRACK_OBSERVED_CENTRES_BASIS_POINTS.len()
    );
    assert_eq!(
        sample_frames.len(),
        CC7_TRACK_OBSERVED_CONFIDENCE_BASIS_POINTS.len()
    );

    let mut worst = 0_i64;
    for sample in observations {
        let frame = sample["local_frame"].as_i64().unwrap();
        let index = sample_frames
            .iter()
            .position(|candidate| *candidate == frame)
            .expect("every observation is a contract sample frame");
        let analytic = CC7_TRACK_ANALYTIC_CENTRES_BASIS_POINTS[index];
        for (axis, key) in ["center_x_basis_points", "center_y_basis_points"]
            .into_iter()
            .enumerate()
        {
            let error = (sample[key].as_i64().unwrap() - analytic[axis]).abs();
            worst = worst.max(error);
            assert!(
                error <= CC7_TRACK_TOLERANCE_BASIS_POINTS,
                "frame {frame} axis {axis} is {error} bp off the analytic centre: {sample}"
            );
        }
        assert!(
            sample["confidence_basis_points"].as_i64().unwrap()
                >= CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS
        );
        assert_eq!(
            [
                sample["center_x_basis_points"].as_i64().unwrap(),
                sample["center_y_basis_points"].as_i64().unwrap(),
            ],
            CC7_TRACK_OBSERVED_CENTRES_BASIS_POINTS[index],
            "frame {frame} is not the pinned observed centre: {sample}"
        );
        assert_eq!(
            sample["confidence_basis_points"].as_i64().unwrap(),
            CC7_TRACK_OBSERVED_CONFIDENCE_BASIS_POINTS[index],
            "frame {frame} is not the pinned observed confidence: {sample}"
        );
    }
    eprintln!(
        "CC7 (f) measured: worst raw observation error {worst} bp; occluded confidence {}",
        low[0]["confidence_basis_points"]
    );
    assert!(
        low[0]["confidence_basis_points"].as_i64().unwrap() < CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS
    );
    let occluded = sample_frames.len() - 1;
    assert_eq!(
        [
            low[0]["center_x_basis_points"].as_i64().unwrap(),
            low[0]["center_y_basis_points"].as_i64().unwrap(),
        ],
        CC7_TRACK_OBSERVED_CENTRES_BASIS_POINTS[occluded],
        "the occluded sample is not the pinned frozen centre: {}",
        low[0]
    );
    assert_eq!(
        low[0]["confidence_basis_points"].as_i64().unwrap(),
        CC7_TRACK_OBSERVED_CONFIDENCE_BASIS_POINTS[occluded],
        "the occluded sample is not the pinned confidence: {}",
        low[0]
    );

    let defaulted = invoke_capability(
        &client,
        "track_matte_window",
        track_arguments(
            CC7_DEFAULT_MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS,
            CC7_TRACK_STEP_FRAMES,
        ),
    )
    .await;
    let defaulted_body = defaulted.structured_content.as_ref().unwrap();
    assert_eq!(defaulted.is_error, Some(false), "{defaulted_body}");
    assert!(
        defaulted_body["low_confidence_samples"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the 5000 default drops nothing: {defaulted_body}"
    );
    assert_ne!(
        CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS,
        CC7_DEFAULT_MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS
    );

    let plan_id = tracked_body["prepared_edit_plan"]["plan_id"].clone();
    let committed = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"plan_id": plan_id, "expected_revision": tracked_revision})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );
    assert_eq!(cc7_revision(&client).await, tracked_revision + 1);
    assert_eq!(
        query_document(&core),
        expected,
        "the committed document must equal cc7_canonical_operations(TrackedSecondary)"
    );

    let tracked_document = query_document(&core);
    let tracked_effects = &tracked_document.tracks[0].clips[0].effects;
    assert_eq!(tracked_effects.len(), 1, "{tracked_effects:?}");
    for (axis, name) in CC7_F_KEYFRAMED_PARAMETERS.into_iter().enumerate() {
        let curve = tracked_effects[0]
            .keyframes
            .get(name)
            .unwrap_or_else(|| panic!("the (f) commit must write a {name} curve"));
        let smoothed = cc7_track_keyframe_centres(axis);
        assert_eq!(
            curve.keyframes.len(),
            smoothed.len(),
            "{name} must carry one keyframe per surviving sample"
        );
        for (index, keyframe) in curve.keyframes.iter().enumerate() {
            assert_eq!(
                keyframe.at.0, CC7_TRACK_SURVIVING_SAMPLE_FRAMES[index],
                "{name} keyframe {index} is at the wrong frame"
            );
            assert_eq!(
                keyframe.value, smoothed[index],
                "{name} keyframe {index} is not the smoother's value for the pinned observations"
            );
        }
    }

    let context = invoke_capability(&client, "get_color_context", json!({})).await;
    let context = context.structured_content.as_ref().unwrap();
    let manifest_nodes = context["clips"][0]["color_nodes"].as_array().unwrap();
    assert_eq!(manifest_nodes.len(), 1, "{context}");
    let node = &manifest_nodes[0];
    assert_eq!(node["kind"], "primary_correction", "{node}");
    assert_eq!(
        node["parameters"]["saturation_percent"], CC7_SECONDARY_SATURATION_PERCENT,
        "{node}"
    );
    assert_eq!(node["matte"]["enabled"], true, "{node}");
    assert_eq!(node["matte"]["window_count"], 1, "{node}");
    assert_eq!(node["matte"]["qualifier"]["enabled"], false, "{node}");
    let windows = node["matte"]["windows"].as_array().unwrap();
    assert_eq!(windows.len(), 1, "{node}");
    assert_eq!(
        windows[0]["half_width_basis_points"], CC7_TRACK_SEEDED_WINDOW_HALF_WIDTH_BASIS_POINTS,
        "{node}"
    );
    assert_eq!(
        windows[0]["half_height_basis_points"], CC7_TRACK_SEEDED_WINDOW_HALF_HEIGHT_BASIS_POINTS,
        "{node}"
    );
    assert_eq!(
        windows[0]["center_x_basis_points"], CC7_TRACK_SEEDED_WINDOW_CENTRE_BASIS_POINTS[0],
        "{node}"
    );
    assert_eq!(
        windows[0]["center_y_basis_points"], CC7_TRACK_SEEDED_WINDOW_CENTRE_BASIS_POINTS[1],
        "{node}"
    );

    let gpu_may_skip = std::env::var("KINEWRIGHT_GPU_TESTS_MAY_SKIP")
        .ok()
        .as_deref()
        == Some("1");
    for frame in [0_usize, 2, 4, 6, 9].map(|index| sample_frames[index]) {
        let inspect = invoke_capability(
            &client,
            "inspect_grade_matte",
            json!({
                "expected_revision": tracked_revision + 1,
                "clip_id": CC7_SINGLE_CLIP_ID.0,
                "effect_id": effect_id,
                "timecode": frame,
            }),
        )
        .await;
        let body = inspect.structured_content.as_ref().unwrap();
        if inspect.is_error == Some(true) {
            assert!(
                gpu_may_skip,
                "inspect_grade_matte refused: {body}. Set KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 to \
                 accept an unavailable matte proof on a machine with no usable adapter."
            );
            assert_eq!(body["code"], "matte_proof_unavailable");
            assert_eq!(body["applied"], false);
            eprintln!(
                "SKIPPED: KINEWRIGHT_GPU_TESTS_MAY_SKIP=1 and this build cannot render a matte \
                 proof; scenario (f)'s coverage at frame {frame} was not measured."
            );
            continue;
        }
        let statistics = &body["statistics"];
        let total = statistics["total_pixel_count"].as_u64().unwrap();
        let covered = statistics["covered_pixel_count"].as_u64().unwrap();
        assert!(covered > 0, "frame {frame} covered nothing: {statistics}");
        assert!(
            covered < total,
            "frame {frame} covered the whole raster: {statistics}"
        );
    }

    // CC7 §4(f)(4): (f2), the two-sample total loss.
    let refused = invoke_capability(
        &client,
        "track_matte_window",
        json!({
            "expected_revision": tracked_revision + 1,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "effect_id": effect_id,
            "window_index": 0,
            "start_local_frame": CC7_TRACK_RANGE_START_LOCAL_FRAME,
            "end_local_frame": CC7_TRACK_RANGE_END_LOCAL_FRAME,
            "step_frames": CC7_TRACK_F2_STEP_FRAMES,
            "search_radius_percent": CC7_TRACK_SEARCH_RADIUS_PERCENT,
            "max_width": CC7_TRACK_MAX_WIDTH,
            "minimum_confidence_basis_points": CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS,
        }),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    let refused_body = refused.structured_content.as_ref().unwrap();
    assert_eq!(
        refused_body["code"], "tracking_confidence_too_low",
        "{refused_body}"
    );
    assert_eq!(refused_body["applied"], false, "{refused_body}");
    assert_eq!(refused_body["evidence_only"], true, "{refused_body}");
    let details = &refused_body["details"];
    assert_eq!(details["field"], "minimum_confidence_basis_points");
    assert_eq!(details["observed"]["surviving_samples"], 1, "{details}");
    assert_eq!(
        details["observed"]["total_samples"],
        CC7_TRACK_F2_SAMPLE_FRAMES.len(),
        "{details}"
    );
    assert_eq!(
        details["observed"]["minimum_confidence_basis_points"],
        CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS
    );
    assert_eq!(
        details["allowed"]["minimum_surviving_samples"], CC7_MATTE_TRACK_MINIMUM_SAMPLES,
        "{details}"
    );
    assert_eq!(
        details["observed"]["low_confidence_samples"][0]["local_frame"],
        CC7_TRACK_F2_SAMPLE_FRAMES[1]
    );
    assert!(
        details["recovery_action"]
            .as_str()
            .is_some_and(|action| action.contains("minimum_confidence_basis_points")),
        "{details}"
    );
    eprintln!(
        "CC7 (f2) measured: occluded confidence {}",
        details["observed"]["low_confidence_samples"][0]["confidence_basis_points"]
    );

    let permissive = invoke_capability(
        &client,
        "track_matte_window",
        json!({
            "expected_revision": tracked_revision + 1,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "effect_id": effect_id,
            "window_index": 0,
            "start_local_frame": CC7_TRACK_RANGE_START_LOCAL_FRAME,
            "end_local_frame": CC7_TRACK_RANGE_END_LOCAL_FRAME,
            "step_frames": CC7_TRACK_F2_STEP_FRAMES,
            "search_radius_percent": CC7_TRACK_SEARCH_RADIUS_PERCENT,
            "max_width": CC7_TRACK_MAX_WIDTH,
            "minimum_confidence_basis_points":
                CC7_DEFAULT_MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS,
        }),
    )
    .await;
    let permissive_body = permissive.structured_content.as_ref().unwrap();
    assert_eq!(permissive.is_error, Some(false), "{permissive_body}");
    assert_eq!(
        permissive_body["observations"].as_array().unwrap().len(),
        CC7_TRACK_F2_SAMPLE_FRAMES.len(),
        "at 5000 both (f2) samples survive: {permissive_body}"
    );

    // Nothing after the one tracked commit moved the timeline.
    assert_eq!(cc7_revision(&client).await, tracked_revision + 1);
    client.cancel().await.unwrap();
    server.shutdown();
}

/// CC7 §4(f)(4), §11.2.28's agent half: the **(f2) failing direction**.
///
/// The identical two-sample range at the tool's own
/// `DEFAULT_MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS = 5 000` does **not**
/// refuse, so `CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS` is what produced
/// `cc7_f_tracked_secondary_drops_only_the_occluded_samples`' refusal rather
/// than the recipe alone. Stated as its own test because a floor nobody can
/// show is load-bearing is decoration.
#[tokio::test(flavor = "multi_thread")]
async fn cc7_f2_the_default_floor_does_not_refuse() {
    let generated = cc7_tracked_source();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let revision = cc7_revision(&client).await;
    let plan = invoke_capability(
        &client,
        "plan_secondary_correction",
        json!({
            "expected_revision": revision,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "node_kind": "primary_correction",
            "windows": [{
                "center_x": CC7_TRACK_SEEDED_WINDOW_CENTRE_BASIS_POINTS[0],
                "center_y": CC7_TRACK_SEEDED_WINDOW_CENTRE_BASIS_POINTS[1],
                "half_width": CC7_TRACK_SEEDED_WINDOW_HALF_WIDTH_BASIS_POINTS,
                "half_height": CC7_TRACK_SEEDED_WINDOW_HALF_HEIGHT_BASIS_POINTS,
            }],
            "timecode": 0,
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{:?}", plan.structured_content);
    let plan = plan.structured_content.as_ref().unwrap().clone();
    let effect_id = plan["target_effect_id"].as_u64().unwrap();
    let prepared = prepare_plan(&client, revision, plan["operations"].clone()).await;
    assert_eq!(prepared.is_error, Some(false));
    assert_eq!(
        client
            .call_tool(commit_request(revision, &prepared))
            .await
            .unwrap()
            .is_error,
        Some(false)
    );
    let tracked_revision = revision + 1;

    let f2 = |floor: i64| {
        json!({
            "expected_revision": tracked_revision,
            "clip_id": CC7_SINGLE_CLIP_ID.0,
            "effect_id": effect_id,
            "window_index": 0,
            "start_local_frame": CC7_TRACK_RANGE_START_LOCAL_FRAME,
            "end_local_frame": CC7_TRACK_RANGE_END_LOCAL_FRAME,
            "step_frames": CC7_TRACK_F2_STEP_FRAMES,
            "search_radius_percent": CC7_TRACK_SEARCH_RADIUS_PERCENT,
            "max_width": CC7_TRACK_MAX_WIDTH,
            "minimum_confidence_basis_points": floor,
        })
    };

    let refused = invoke_capability(
        &client,
        "track_matte_window",
        f2(CC7_TRACK_MIN_CONFIDENCE_BASIS_POINTS),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(
        refused.structured_content.as_ref().unwrap()["code"],
        "tracking_confidence_too_low"
    );

    let permitted = invoke_capability(
        &client,
        "track_matte_window",
        f2(CC7_DEFAULT_MATTE_TRACK_MINIMUM_CONFIDENCE_BASIS_POINTS),
    )
    .await;
    let permitted_body = permitted.structured_content.as_ref().unwrap();
    assert_eq!(permitted.is_error, Some(false), "{permitted_body}");
    assert!(
        permitted_body["low_confidence_samples"]
            .as_array()
            .unwrap()
            .is_empty(),
        "the 5000 default drops neither (f2) sample: {permitted_body}"
    );
    assert_eq!(
        permitted_body["observations"].as_array().unwrap().len(),
        CC7_TRACK_F2_SAMPLE_FRAMES.len()
    );

    // Neither call moved the timeline: both are evidence-only.
    assert_eq!(cc7_revision(&client).await, tracked_revision);
    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU4 §6.1 rule 130: 12 s of steady 440 Hz music at 30 fps, the bed the duck
/// rides on.
///
/// A steady tone is deliberate: the ducked and the un-ducked measurement
/// windows sit at different *times*, so anything but constant material would
/// fold a content difference into the delta rule 130 attributes to the duck.
fn au4_music_media() -> GeneratedMedia {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=440:sample_rate=48000",
        "-frames:v",
        "360",
        "-t",
        "12.0",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    arguments.extend(["-c:a", "aac", "-shortest"]);
    GeneratedMedia::ffmpeg("au4-duck-music", &arguments, "mp4")
}

/// AU4 §6.1 rule 130: 12 s of digital silence carrying one gated burst from
/// 2.0 s to 4.0 s, so the merged dialogue span is `[60, 120)` in project
/// frames and the held floor `[60, 126)`.
///
/// The 6.0 s to 8.0 s stretch is silent, which is what gives the un-ducked
/// measurement window rule 128.2 needs — the gap from the release key at 138
/// to the end of the project is 222 frames, far past `release + 400 ms`.
fn au4_dialogue_media() -> GeneratedMedia {
    let mut arguments = vec![
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=320x180:rate=30",
        "-f",
        "lavfi",
        "-i",
        "aevalsrc=0.30*sin(2*PI*300*t)*between(t\\,2\\,3.999):s=48000",
        "-frames:v",
        "360",
        "-t",
        "12.0",
    ];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    arguments.extend(["-c:a", "aac", "-shortest"]);
    GeneratedMedia::ffmpeg("au4-duck-dialogue", &arguments, "mp4")
}

/// AU4 §6.1 rule 130: the accepted error between the requested depth and the
/// measured un-ducked/ducked delta, in hundredths of LU.
const PLAN_DUCKING_DEPTH_BUDGET_HUNDREDTHS: i64 = 50;

/// AU4 §7 B11, rule 130: `plan_audio_ducking` converges through the real
/// engine.
///
/// On AU3's planner template: invoke, assert the structured windows and the
/// relative keying, commit, assert the committed `TrackMix.gain_curve`, then
/// re-measure the music stem with `get_audio_levels` over a ducked window and
/// an un-ducked window and assert the two differ by the requested depth.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(clippy::too_many_lines)]
async fn au4_plan_audio_ducking_converges_through_the_real_engine() {
    let music_media = au4_music_media();
    let dialogue_media = au4_dialogue_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let music = media.probe(music_media.path()).unwrap();
    let dialogue = media.probe(dialogue_media.path()).unwrap();
    assert_eq!(music.duration, TimeCode(360), "12 s at 30 fps");
    assert_eq!(dialogue.duration, TimeCode(360));

    let mut document = single_clip_document(music.clone());
    document.media_pool.push(dialogue.clone());
    document.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Audio,
        name: None,
        sync_lock: false,
        clips: vec![Clip {
            enabled: true,
            enabled_curve: None,
            id: ClipId(2),
            asset: dialogue.id,
            source_range: TimeCode::ZERO..dialogue.duration,
            content: kinewright_core::ClipContent::Media,
            timeline_start: TimeCode::ZERO,
            effects: Vec::new(),
            transition_in: None,
            link: None,
            picture_only: false,
            audio_gain_tenth_db: 0,
            audio_fade_in_frames: TimeCode::ZERO,
            audio_fade_out_frames: TimeCode::ZERO,
            speed_percent: 100,
            audio_gain_curve: None,
            blend_mode: kinewright_core::BlendMode::Normal,
            track_matte: None,
            parent: None,
            time_remap: None,
        }],
    });
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let depth = -120_i64;
    let arguments = json!({
        "music_track": 1,
        "dialogue_tracks": [2],
        "depth_tenth_db": depth,
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    let planned = loop {
        let result = invoke_capability(&client, "plan_audio_ducking", arguments.clone()).await;
        if result.is_error == Some(false) {
            break result;
        }
        let text = result.content[0].as_text().unwrap().text.clone();
        assert!(
            text.contains("silence analysis is not ready"),
            "the only expected refusal here is a pending analysis: {text}"
        );
        assert!(
            std::time::Instant::now() < deadline,
            "silence analysis did not finish: {text}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    };

    let body = planned.structured_content.as_ref().unwrap();
    let revision = body["timeline_revision"].as_u64().unwrap();
    assert_eq!(
        body["windows"],
        json!([{"start_frame": 60, "end_frame": 126}]),
        "the 2.0-4.0 s burst plus the 200 ms hold is a 66-frame floor: {body}"
    );
    assert_eq!(body["parked_gain_tenth_db"], 0);
    assert_eq!(
        body["ducked_gain_tenth_db"].as_i64().unwrap(),
        body["parked_gain_tenth_db"].as_i64().unwrap() + depth
    );
    assert_eq!(body["keyframe_count"], 4);
    let plan_measured = body["measured"].clone();
    assert!(
        plan_measured["delta_hundredths"].is_i64(),
        "both flat windows clear the gating block by a wide margin: {body}"
    );
    assert_eq!(
        body["measurement_unavailable_reason"],
        serde_json::Value::Null
    );

    let plan_id = body["prepared_edit_plan"]["plan_id"].clone();
    let committed = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"plan_id": plan_id, "expected_revision": revision})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );

    let document = query_document(&core);
    let curve = document
        .track_mix(TrackId(1))
        .gain_curve
        .expect("the plan commits a gain curve on the music track");
    assert_eq!(curve.keyframes.len(), 4, "{curve:?}");
    assert_eq!(curve.keyframes.first().unwrap().at, TimeCode(55));
    assert_eq!(curve.keyframes.last().unwrap().at, TimeCode(138));
    assert_eq!(curve.value_at(TimeCode(60)), Some(depth));
    assert_eq!(curve.value_at(TimeCode(125)), Some(depth));
    assert_eq!(curve.value_at(TimeCode(200)), Some(0));

    let ducked = au4_music_track_loudness(&client, 66, 120).await;
    let unducked = au4_music_track_loudness(&client, 180, 240).await;
    let delta = ducked - unducked;
    println!(
        "AU4_DUCK depth={depth} unducked={unducked} ducked={ducked} delta={delta} budget={PLAN_DUCKING_DEPTH_BUDGET_HUNDREDTHS}"
    );
    assert!(
        (delta - depth * 10).abs() <= PLAN_DUCKING_DEPTH_BUDGET_HUNDREDTHS,
        "the committed ride must really move the music stem by {depth} tenth dB: \
         unducked={unducked} ducked={ducked} delta={delta}"
    );
    assert!(
        (plan_measured["delta_hundredths"].as_i64().unwrap() - delta).abs()
            <= PLAN_DUCKING_DEPTH_BUDGET_HUNDREDTHS,
        "plan {plan_measured} against re-measured {delta}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// The music track's integrated loudness over one project window.
async fn au4_music_track_loudness(
    client: &RunningService<RoleClient, ()>,
    start_frame: i64,
    end_frame: i64,
) -> i64 {
    let levels = invoke_capability(
        client,
        "get_audio_levels",
        json!({"start_frame": start_frame, "end_frame": end_frame}),
    )
    .await;
    assert_eq!(levels.is_error, Some(false), "{levels:?}");
    let report = &levels.structured_content.as_ref().unwrap()["report"];
    assert_eq!(
        report["master"]["sample_rate"].as_u64(),
        Some(kinewright_agent::MIX_MEASUREMENT_SAMPLE_RATE),
        "the real mix path measures at the rate the agent's constant claims: {report}"
    );
    report["tracks"]
        .as_array()
        .unwrap()
        .iter()
        .find(|track| track["track"] == 1)
        .expect("the music track is reported")["levels"]["integrated_lufs_hundredths"]
        .as_i64()
        .expect("the music stem is not silent")
}

/// AU4 §7 B12: `plan_clip_fades` through the real engine and the live
/// endpoint.
///
/// The measurement is the real mix path, so the head and tail windows are
/// decoded, not scripted; the clip is a full-scale-ish steady tone, so both
/// windows read well above the -4000 hundredth default. The plan emits
/// `SetClipAudio` only, and the committed document carries the fades and
/// nothing else.
///
/// **AU5 §7 A17's regression.** AU4's two 400 ms `mix_levels` renders per clip
/// became one `mix_window_levels` pass per track (§3.8 rule 67), and this test
/// is the proof that the accessor agrees with the thing it replaced: the same
/// fixture proposes the same fades — the editor's 7-frame fade-in kept, a
/// 1-frame fade-out added — over a 20 ms RMS window instead of a 400 ms true
/// peak. Only the window figures and the name of the published evidence move.
#[tokio::test(flavor = "multi_thread")]
async fn au4_plan_clip_fades_measures_the_real_mix_and_commits_set_clip_audio() {
    let generated = au4_music_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let mut document = single_clip_document(asset);
    // An editor-set fade-in the planner must not overwrite.
    document.tracks[0].clips[0].audio_fade_in_frames = TimeCode(7);
    document.tracks[0].clips[0].audio_gain_tenth_db = -35;
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let misspelled = client
        .call_tool(
            CallToolRequestParams::new("invoke_capability").with_arguments(
                json!({
                    "name": "plan_clip_fades",
                    "arguments": {"threshold_dbfs_hundreths": -4_000}
                })
                .as_object()
                .unwrap()
                .clone(),
            ),
        )
        .await
        .expect_err("an unknown field is refused");
    assert!(
        misspelled
            .to_string()
            .contains("unknown field `threshold_dbfs_hundreths`"),
        "{misspelled}"
    );

    let planned = invoke_capability(&client, "plan_clip_fades", json!({"tracks": [1]})).await;
    assert_eq!(planned.is_error, Some(false), "{planned:?}");
    let body = planned.structured_content.as_ref().unwrap();
    let revision = body["timeline_revision"].as_u64().unwrap();
    // Rule 131 in the terms B12 asks for, on AU5's window.
    assert_eq!(body["window_milliseconds"], 20);
    assert_eq!(body["window_sample_frames"], 960);
    assert_eq!(body["window_project_frames"], 1);
    assert_eq!(body["fade_frames"], 1, "20 ms is 1 project frame at 30 fps");
    assert_eq!(body["skipped"], json!([]));
    let clips = body["clips"].as_array().unwrap();
    assert_eq!(clips.len(), 1, "{body}");
    assert_eq!(clips[0]["fade_in_frames"], 7, "a non-zero fade is kept");
    assert_eq!(clips[0]["fade_out_frames"], 1);
    assert!(
        clips[0]["tail_dbfs_hundredths"].as_i64().unwrap() > -4_000,
        "the sine's tail window is hot: {body}"
    );

    let plan_id = body["prepared_edit_plan"]["plan_id"].clone();
    let committed = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"plan_id": plan_id, "expected_revision": revision})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );

    let clip = query_document(&core).tracks[0].clips[0].clone();
    assert_eq!(clip.audio_fade_in_frames, TimeCode(7));
    assert_eq!(clip.audio_fade_out_frames, TimeCode(1));
    assert_eq!(
        clip.audio_gain_tenth_db, -35,
        "SetClipAudio carries the existing gain through"
    );
    assert!(
        clip.audio_gain_curve.is_none(),
        "rule 133: the fade planner adds no curve"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU5 §3.11(e): the SNR gain `plan_dialogue_repair` must buy on fixture (a)
/// at its **default** `reduction_tenth_db` of 120, in hundredths of a dB.
///
/// Part A's own lane gates the same fixture at 600 hundredths with the
/// reduction set to 200; the planner's default asks for 12 dB rather than 20,
/// so the contract halves the budget and expects roughly 12 dB measured — a
/// margin of about 4x.
const PLAN_REPAIR_SNR_GAIN_BUDGET_HUNDREDTHS: i64 = 300;

/// AU5 §3.11(a): 3 s of 48 kHz stereo — `[0, 1 s)` noise only, `[1, 2.5 s)`
/// tone plus noise, `[2.5, 3 s)` noise only.
///
/// The noise is `pseudo_random_amplitude(144_000, 0.010)`, whose first
/// argument is a **sample** count, so this is 3 s of MONO samples at
/// `0.010/sqrt(3) = 5.774e-3` RMS = -44.77 dBFS; the 1 kHz tone is
/// `0.200/sqrt(2) = 0.14142` = -16.99 dBFS. The sum is interleaved to stereo
/// here, because the promoted helpers are mono and their signatures did not
/// change (AU5 §0 R45).
///
/// The two noise-only stretches are what make this fixture work end to end:
/// they are 27 dB under the tone, so the silence detector finds them and
/// rule 107's profile has something to learn from, and they are where the
/// 10th-percentile floor lives, so a real floor drop moves the measured SNR.
fn au5_repair_media() -> GeneratedMedia {
    let mut mono = kinewright_media::test_support::pseudo_random_amplitude(144_000, 0.010);
    for (index, sample) in kinewright_media::test_support::tone(1_000.0, 0.200, 48_000, 72_000)
        .into_iter()
        .enumerate()
    {
        mono[48_000 + index] += sample;
    }
    let stereo = mono
        .iter()
        .flat_map(|sample| [*sample, *sample])
        .collect::<Vec<_>>();
    GeneratedMedia::from_bytes(
        "au5-repair-noisy",
        "wav",
        &kinewright_media::test_support::wav_f32(&stereo, 48_000, 2),
    )
}

/// AU5 §7 B10's negative arm: **clean** material — 1 s of digital silence
/// followed by 2 s of a 440 Hz tone, 48 kHz stereo.
///
/// The digital silence is deliberate. It gives the silence detector a span to
/// find, so the planner reaches its measured loop rather than refusing at the
/// readiness gate; and a profile learned over it reads
/// `PROFILE_BAND_NEUTRAL_TENTH_DB` in all 31 bands, which AU5 §2.1 rule 5 / R4
/// define as unity gain. The denoiser is then an exact identity, so the
/// measured SNR gain is zero and the planner has to refuse.
fn au5_clean_media() -> GeneratedMedia {
    let mut mono = vec![0.0_f32; 48_000];
    mono.extend(kinewright_media::test_support::tone(
        440.0, 0.300, 48_000, 96_000,
    ));
    let stereo = mono
        .iter()
        .flat_map(|sample| [*sample, *sample])
        .collect::<Vec<_>>();
    GeneratedMedia::from_bytes(
        "au5-repair-clean",
        "wav",
        &kinewright_media::test_support::wav_f32(&stereo, 48_000, 2),
    )
}

/// One audio-only asset on one audio track, whole.
fn au5_audio_document(asset: MediaAsset) -> Document {
    let duration = asset.duration;
    Document {
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![Clip {
                enabled: true,
                enabled_curve: None,
                id: ClipId(1),
                asset: asset.id,
                source_range: TimeCode::ZERO..duration,
                content: kinewright_core::ClipContent::Media,
                timeline_start: TimeCode::ZERO,
                effects: Vec::new(),
                transition_in: None,
                link: None,
                picture_only: false,
                audio_gain_tenth_db: 0,
                audio_fade_in_frames: TimeCode::ZERO,
                audio_fade_out_frames: TimeCode::ZERO,
                speed_percent: 100,
                audio_gain_curve: None,
                blend_mode: kinewright_core::BlendMode::Normal,
                track_matte: None,
                parent: None,
                time_remap: None,
            }],
        }],
        media_pool: vec![asset],
        duration,
        ..Document::default()
    }
}

/// AU5 §5.6 rule 107 / B9: invoke a capability, tolerating **exactly one**
/// class of refusal — the asynchronous silence analysis that has not finished
/// yet — on `au4_plan_audio_ducking_converges_through_the_real_engine`'s own
/// template (this file's AU4 lane).
async fn au5_invoke_when_silence_is_ready(
    client: &RunningService<RoleClient, ()>,
    name: &str,
    arguments: serde_json::Value,
) -> CallToolResult {
    let deadline = std::time::Instant::now() + Duration::from_secs(120);
    loop {
        let result = invoke_capability(client, name, arguments.clone()).await;
        if result.is_error == Some(false) {
            return result;
        }
        let text = result.content[0].as_text().unwrap().text.clone();
        if !text.contains("silence analysis is not ready") {
            return result;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "silence analysis did not finish: {text}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The master SNR `get_audio_repair` measures over the whole timeline, in
/// hundredths of a dB.
async fn au5_master_snr(client: &RunningService<RoleClient, ()>) -> i64 {
    let measured = invoke_capability(client, "get_audio_repair", json!({})).await;
    let body = measured.structured_content.as_ref().unwrap();
    assert_eq!(measured.is_error, Some(false), "{body}");
    body["report"]["snr_db_hundredths"]
        .as_i64()
        .unwrap_or_else(|| panic!("the fixture must measure a percentile SNR: {body}"))
}

/// AU5 §7 B10 — **the measured refusal, which is the deliverable.**
///
/// `plan_dialogue_repair` runs on §3.11(a)'s fixture through the real engine,
/// commits, and the SNR is re-measured through `get_audio_repair` — the public
/// inspector, not the planner's own number — against
/// `PLAN_REPAIR_SNR_GAIN_BUDGET_HUNDREDTHS` with its margin printed. The
/// negative arm then runs the same planner on clean material and asserts it
/// **refuses**, names both numbers, and prepares no plan.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au5_plan_dialogue_repair_moves_the_snr_through_the_real_engine() {
    let noisy = au5_repair_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(noisy.path()).unwrap();
    assert_eq!(asset.kind, MediaKind::Audio);
    assert_eq!(asset.duration, TimeCode(90), "3 s at the 30 fps audio grid");
    let core = Core::for_test(au5_audio_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let before = au5_master_snr(&client).await;
    let planned =
        au5_invoke_when_silence_is_ready(&client, "plan_dialogue_repair", json!({"tracks": [1]}))
            .await;
    let body = planned.structured_content.as_ref().unwrap();
    assert_eq!(planned.is_error, Some(false), "{body}");
    assert_eq!(body["reused_existing_bus"], false, "{body}");
    assert_eq!(body["chain_lookahead_milliseconds"], 15, "{body}");
    assert_eq!(
        body["repair_prefix"],
        json!(["audio_denoise", "audio_hum_removal", "audio_declick"]),
        "{body}"
    );
    let learn = &body["learn_range"];
    assert_eq!(learn["track"], 1, "{body}");
    assert!(
        learn["end_frame"].as_i64().unwrap() - learn["start_frame"].as_i64().unwrap() >= 15,
        "the learn range must hold a whole 22,528 sample-frame profile window: {body}"
    );

    let revision = body["timeline_revision"].as_u64().unwrap();
    let plan_id = body["prepared_edit_plan"]["plan_id"].clone();
    let committed = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"plan_id": plan_id, "expected_revision": revision})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );

    // What landed: one bus carrying the three repair nodes at its head.
    let document = query_document(&core);
    assert_eq!(
        document.audio_mix.buses.len(),
        1,
        "{:?}",
        document.audio_mix
    );
    let bus = &document.audio_mix.buses[0];
    assert_eq!(
        bus.effects
            .iter()
            .map(|effect| effect.name.as_str())
            .collect::<Vec<_>>(),
        ["audio_denoise", "audio_hum_removal", "audio_declick"]
    );
    assert_eq!(
        kinewright_core::chain_lookahead_milliseconds(&bus.effects),
        15
    );

    // The engine's own answer, re-measured through the public inspector.
    let after = au5_master_snr(&client).await;
    let gain = after - before;
    let margin = f64::from(i32::try_from(gain).unwrap())
        / f64::from(i32::try_from(PLAN_REPAIR_SNR_GAIN_BUDGET_HUNDREDTHS).unwrap());
    println!(
        "AU5_PLAN_REPAIR_SNR before_hundredths={before} after_hundredths={after} \
         gain_hundredths={gain} budget={PLAN_REPAIR_SNR_GAIN_BUDGET_HUNDREDTHS} margin={margin:.2}"
    );
    assert!(
        gain >= PLAN_REPAIR_SNR_GAIN_BUDGET_HUNDREDTHS,
        "the committed repair must really move the measured SNR: before={before} after={after}"
    );
    assert!(
        margin >= 2.0,
        "AU5 §3.12: every gated term keeps a 2x margin; measured {margin:.2}x"
    );
    assert!(
        (body["measured"]["snr_gain_db_hundredths"].as_i64().unwrap() - gain).abs()
            <= PLAN_REPAIR_SNR_GAIN_BUDGET_HUNDREDTHS,
        "plan {} against re-measured {gain}",
        body["measured"]
    );
    client.cancel().await.unwrap();
    server.shutdown();

    let clean = au5_clean_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(clean.path()).unwrap();
    let core = Core::for_test(au5_audio_document(asset)).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let refused =
        au5_invoke_when_silence_is_ready(&client, "plan_dialogue_repair", json!({"tracks": [1]}))
            .await;
    let text = refused.content[0].as_text().unwrap().text.clone();
    assert_eq!(refused.is_error, Some(true), "{text}");
    assert!(
        refused.structured_content.is_none(),
        "a refusal prepares no plan: {refused:?}"
    );
    assert!(
        text.contains("minimum_snr_gain_db_hundredths 100"),
        "the required number: {text}"
    );
    assert!(
        text.contains("signal-to-noise gain of"),
        "the measured number: {text}"
    );
    assert!(
        text.contains("HIGHER floor and therefore a LOWER gain"),
        "and which way the percentile floor biases it (rule 21): {text}"
    );
    assert_eq!(cc7_revision(&client).await, 0);
    assert!(query_document(&core).audio_mix.buses.is_empty());
    println!("AU5_PLAN_REPAIR_REFUSAL {text}");
    client.cancel().await.unwrap();
    server.shutdown();
}

/// Commit one prepared plan out of a planner's structured content.
async fn au5_commit_prepared(client: &RunningService<RoleClient, ()>, body: &serde_json::Value) {
    let revision = body["timeline_revision"].as_u64().unwrap();
    let plan_id = body["prepared_edit_plan"]["plan_id"].clone();
    let committed = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"plan_id": plan_id, "expected_revision": revision})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );
}

/// AU5 §5.7 rule 111 / B11's R35 arm: give the one existing bus a **non-zero
/// fader and a gain curve**, through the ordinary edit-plan path.
///
/// The neutral-fader fixture alone would not catch a reset, because
/// `gain_tenth_db` is `skip_serializing_if = "i32_is_zero"` and the reset
/// would be invisible in the golden too.
///
/// The values are deliberately **small** — 0.2 dB falling to 0.1 dB — for a
/// reason worth stating: in the normalize-first order the fader is armed
/// *after* the convergence loop has already run, so anything larger would show
/// up as a loudness error the planner never had a chance to absorb, and the
/// tolerance assertion below would be measuring this fixture's own arithmetic
/// instead of the planners'. What R35 needs is a value that is not zero, not a
/// value that is loud.
async fn au5_arm_the_bus_fader(client: &RunningService<RoleClient, ()>, core: &Core) {
    let document = query_document(core);
    let bus = document.audio_mix.buses.last().unwrap().clone();
    let revision = cc7_revision(client).await;
    let effects = serde_json::to_value(&bus.effects).unwrap();
    let prepared = prepare_plan(
        client,
        revision,
        json!([{
            "op": "upsert_audio_bus",
            "bus": {
                "id": bus.id.0,
                "name": bus.name,
                "tracks": [1],
                "gain_tenth_db": -2,
                "gain_curve": {
                    "keyframes": [
                        {"at": 0, "value": -2, "interpolation": "linear"},
                        {"at": 60, "value": -1, "interpolation": "linear"}
                    ]
                },
                "effects": effects
            }
        }]),
    )
    .await;
    assert_eq!(
        prepared.is_error,
        Some(false),
        "{:?}",
        prepared.structured_content
    );
    let committed = client
        .call_tool(commit_request(revision, &prepared))
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?}",
        committed.structured_content
    );
}

/// AU5 §5.7 / B11 — **S7, in either order.**
///
/// `plan_dialogue_repair` and `plan_audio_normalization` run on the same
/// document in both orders and land the same one bus: the repair prefix, then
/// the compressor/gain, then the true-peak limiter, declaring exactly
/// `CHAIN_LOOKAHEAD_MILLISECONDS` = 20 ms — 15 of repair plus 5 of limiter,
/// the whole budget and not a millisecond of slack. In each order the bus's
/// **non-zero fader and gain curve** are armed after the first planner commits
/// and asserted to survive the second (R35), and the committed loudness lands
/// inside AU3's own tolerance, so the four convergence iterations really did
/// converge on the *repaired* loudness rather than on the raw one.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(clippy::too_many_lines)]
async fn au5_the_repair_and_normalization_planners_agree_in_either_order() {
    let target = -1_600_i64;
    let tolerance = 100_i64;
    let normalization = json!({
        "track_ids": [1],
        "target_lufs_hundredths": target,
        "maximum_sample_peak_dbfs_hundredths": -100,
        "tolerance_hundredths": tolerance
    });
    for repair_first in [true, false] {
        let generated = au5_repair_media();
        let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
        let asset = media.probe(generated.path()).unwrap();
        let core = Core::for_test(au5_audio_document(asset)).unwrap();
        let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
        let client =
            ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
                .await
                .unwrap();
        let label = if repair_first {
            "repair-then-normalize"
        } else {
            "normalize-then-repair"
        };

        let first = if repair_first {
            au5_invoke_when_silence_is_ready(
                &client,
                "plan_dialogue_repair",
                json!({"tracks": [1]}),
            )
            .await
        } else {
            invoke_capability(&client, "plan_audio_normalization", normalization.clone()).await
        };
        let body = first.structured_content.as_ref().unwrap().clone();
        assert_eq!(first.is_error, Some(false), "{label}: {body}");
        au5_commit_prepared(&client, &body).await;
        au5_arm_the_bus_fader(&client, &core).await;

        let second = if repair_first {
            invoke_capability(&client, "plan_audio_normalization", normalization.clone()).await
        } else {
            au5_invoke_when_silence_is_ready(
                &client,
                "plan_dialogue_repair",
                json!({"tracks": [1]}),
            )
            .await
        };
        let body = second.structured_content.as_ref().unwrap().clone();
        assert_eq!(
            second.is_error,
            Some(false),
            "{label}: the second planner must EXTEND the first planner's bus rather than refuse \
             the intersection: {body}"
        );
        au5_commit_prepared(&client, &body).await;

        // One bus, whatever the order, and exactly one.
        let document = query_document(&core);
        assert_eq!(
            document.audio_mix.buses.len(),
            1,
            "{label}: {:?}",
            document.audio_mix
        );
        let bus = &document.audio_mix.buses[0];
        let names = bus
            .effects
            .iter()
            .map(|effect| effect.name.as_str())
            .collect::<Vec<_>>();
        assert_eq!(
            &names[..3],
            ["audio_denoise", "audio_hum_removal", "audio_declick"],
            "{label}: the repair prefix is at the HEAD in both orders: {names:?}"
        );
        assert_eq!(
            names.last(),
            Some(&"audio_true_peak_limiter"),
            "{label}: the chain still ends in the inter-sample-aware limiter: {names:?}"
        );
        assert!(
            names[3..names.len() - 1]
                .iter()
                .all(|name| matches!(*name, "audio_compressor" | "audio_gain")),
            "{label}: only the delivery processing sits between them: {names:?}"
        );
        assert!(
            !names.contains(&"audio_limiter"),
            "{label}: never the legacy sample-peak clamp"
        );
        assert_eq!(
            kinewright_core::chain_lookahead_milliseconds(&bus.effects),
            kinewright_core::CHAIN_LOOKAHEAD_MILLISECONDS,
            "{label}: 15 of repair plus 5 of limiter is exactly the budget: {names:?}"
        );
        // R35: every `AudioBus` field except `effects` rides across.
        assert_eq!(bus.gain_tenth_db, -2, "{label}: the fader is not reset");
        let curve = bus
            .gain_curve
            .as_ref()
            .unwrap_or_else(|| panic!("{label}: the gain curve is not dropped"));
        assert_eq!(curve.keyframes.len(), 2, "{label}: {curve:?}");
        assert_eq!(curve.keyframes[0].value, -2, "{label}");
        assert_eq!(curve.keyframes[1].value, -1, "{label}");
        assert_eq!(bus.tracks, vec![TrackId(1)], "{label}");
        let mut ids = bus
            .effects
            .iter()
            .map(|effect| effect.id.0)
            .collect::<Vec<_>>();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), bus.effects.len(), "{label}: {:?}", bus.effects);

        let levels = invoke_capability(&client, "get_audio_levels", json!({})).await;
        let levels = levels.structured_content.as_ref().unwrap();
        let measured = levels["report"]["master"]["integrated_lufs_hundredths"]
            .as_i64()
            .unwrap_or_else(|| panic!("{label}: the committed mix must measure: {levels}"));
        println!(
            "AU5_REPAIR_NORMALIZE order={label} measured_lufs_hundredths={measured} \
             target={target} tolerance={tolerance} error={}",
            (measured - target).abs()
        );
        assert!(
            (measured - target).abs() <= tolerance,
            "{label}: the committed loudness must sit inside AU3's tolerance: {measured}"
        );
        client.cancel().await.unwrap();
        server.shutdown();
    }
}

/// AU5 §5.8 rule 115: approve the one confirmation `capture_room_tone` raises,
/// asserting the sentence the operator is actually shown.
async fn au5_approve_capture(broker: kinewright_agent::ConfirmationBroker, approve: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(request) = broker.pending_requests().into_iter().next() {
            assert_eq!(request.tool_name, "capture_room_tone");
            assert!(
                request.description.contains("room-tone store"),
                "the operator is told where the bytes go: {}",
                request.description
            );
            assert!(
                request.description.contains("source frames 0..30"),
                "and which range is captured: {}",
                request.description
            );
            if approve {
                assert!(broker.approve(request.id));
            } else {
                assert!(broker.reject(request.id, "not this take"));
            }
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "capture_room_tone must publish a confirmation before it writes a byte"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

/// AU5 §7 B2 and B7 — capture, fill, and both idempotences, through the real
/// store and the real decoder.
///
/// The timeline is §5.4's shape: clip A over source `0..30`, a **30-frame
/// interior gap**, clip B over source `0..30`. One second of the fixture's
/// leading noise is captured into the project's room-tone store, one
/// `plan_room_tone_fill` fills the gap with a single butt-joined tile, and
/// both halves are then re-run to prove they are no-ops: a second identical
/// capture returns the same `asset_id` and emits **no** operation, and a
/// second fill proposes nothing, because a filled gap is not a gap.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn au5_capture_room_tone_and_fill_a_gap_through_the_real_store() {
    let generated = au5_repair_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    let clip = |id: u64, at: i64| Clip {
        enabled: true,
        enabled_curve: None,
        id: ClipId(id),
        asset: asset.id,
        source_range: TimeCode::ZERO..TimeCode(30),
        content: kinewright_core::ClipContent::Media,
        timeline_start: TimeCode(at),
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: kinewright_core::BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    };
    let document = Document {
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![clip(1, 0), clip(2, 60)],
        }],
        media_pool: vec![asset.clone()],
        duration: TimeCode(90),
        ..Document::default()
    };
    let core = Core::for_test(document).unwrap();
    let project = kinewright_media::test_support::TempDirectory::new("au5-room-tone");
    let handle = Arc::new(std::sync::RwLock::new(Some(
        project.path("show.kinewright"),
    )));
    let server = McpServer::start_isolated_with_project_path(
        core.clone(),
        media.clone(),
        media,
        Arc::clone(&handle),
    )
    .unwrap();
    let confirmations = server.confirmations();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let capture = json!({
        "expected_revision": 0,
        "asset_id": asset.id.0,
        "source_start_frame": 0,
        "source_end_frame": 30
    });
    let (refused, ()) = tokio::join!(
        invoke_capability(&client, "capture_room_tone", capture.clone()),
        au5_approve_capture(confirmations.clone(), false),
    );
    assert_eq!(refused.is_error, Some(true));
    let body = refused.structured_content.as_ref().unwrap();
    assert_eq!(body["code"], "capture_refused", "{body}");
    assert_eq!(body["details"]["store_file_written"], false, "{body}");
    assert_eq!(body["details"]["document_changed"], false, "{body}");
    assert!(
        !project.path("show.kinewright-assets").exists(),
        "a refused capture leaves no store directory behind"
    );

    let (captured, ()) = tokio::join!(
        invoke_capability(&client, "capture_room_tone", capture.clone()),
        au5_approve_capture(confirmations.clone(), true),
    );
    let body = captured.structured_content.as_ref().unwrap();
    assert_eq!(captured.is_error, Some(false), "{body}");
    assert_eq!(body["applied"], true, "{body}");
    assert_eq!(body["reused_existing_asset"], false, "{body}");
    let tone = &body["room_tone_asset"];
    assert_eq!(tone["milliseconds"], 1_000, "{tone}");
    assert_eq!(tone["sample_frames"], 48_000, "{tone}");
    assert_eq!(
        tone["frames"], 30,
        "1 s is a whole 30 fps asset frame count: {tone}"
    );
    assert_eq!(tone["fps"], "30/1", "an audio-only asset probes at 30 fps");
    let name = tone["name"].as_str().unwrap();
    assert!(name.starts_with("Room tone — "), "{tone}");
    assert!(
        !name.contains(tone["sha256"].as_str().unwrap()),
        "the registered name must not be the digest `probe_path` read off the store file: {tone}"
    );
    assert!(
        name.ends_with(&document_source_name(&core, asset.id)),
        "it names the SOURCE the tone was captured from: {tone}"
    );
    let store_path = PathBuf::from(tone["store_path"].as_str().unwrap());
    assert!(store_path.is_file(), "{store_path:?}");
    assert_eq!(
        store_path.parent().unwrap().file_name().unwrap(),
        "room-tone"
    );
    assert_eq!(
        store_path.file_stem().unwrap().to_str().unwrap(),
        tone["sha256"].as_str().unwrap(),
        "the store is content-addressed"
    );

    // Exactly one operation landed, and it was an AddAsset.
    let document = query_document(&core);
    assert_eq!(document.media_pool.len(), 2, "{:?}", document.media_pool);
    let room_tone = document.media_pool.last().unwrap();
    assert_eq!(room_tone.duration, TimeCode(30));
    assert_eq!(room_tone.name, name);
    let after_capture = cc7_revision(&client).await;
    assert_eq!(after_capture, 1, "one AddAsset, one revision");
    let jobs = invoke_capability(
        &client,
        "get_analysis_status",
        json!({"asset_id": room_tone.id.0}),
    )
    .await;
    let jobs = jobs.structured_content.as_ref().unwrap();
    let jobs = jobs["jobs"].as_array().unwrap();
    assert!(
        !jobs.is_empty(),
        "the status surface must report every kind"
    );
    for job in jobs {
        assert!(
            matches!(job["phase"].as_str(), Some("not_requested" | "unavailable")),
            "the capture must queue no analysis at all: {job}"
        );
    }

    let (again, ()) = tokio::join!(
        invoke_capability(
            &client,
            "capture_room_tone",
            json!({
                "expected_revision": after_capture,
                "asset_id": asset.id.0,
                "source_start_frame": 0,
                "source_end_frame": 30
            })
        ),
        au5_approve_capture(confirmations.clone(), true),
    );
    let body = again.structured_content.as_ref().unwrap();
    assert_eq!(again.is_error, Some(false), "{body}");
    assert_eq!(body["reused_existing_asset"], true, "{body}");
    assert_eq!(body["applied"], false, "{body}");
    assert_eq!(
        body["room_tone_asset"]["asset_id"], room_tone.id.0,
        "{body}"
    );
    assert_eq!(body["room_tone_asset"]["name"], room_tone.name, "{body}");
    assert_eq!(body["room_tone_asset"]["sha256"], tone["sha256"], "{body}");
    assert_eq!(
        body["room_tone_asset"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        tone.as_object().unwrap().keys().collect::<Vec<_>>(),
        "the two branches publish the same key set"
    );
    assert_eq!(cc7_revision(&client).await, after_capture);

    let planned = invoke_capability(&client, "plan_room_tone_fill", json!({"track": 1})).await;
    let body = planned.structured_content.as_ref().unwrap();
    assert_eq!(planned.is_error, Some(false), "{body}");
    assert_eq!(body["asset_id"], room_tone.id.0, "{body}");
    assert_eq!(
        body["gaps"],
        json!([{"start": 30, "end": 60, "tiles": 1, "skipped_reason": null}]),
        "{body}"
    );
    au5_commit_prepared(&client, body).await;

    let document = query_document(&core);
    let filled = document.tracks[0]
        .clips
        .iter()
        .find(|clip| clip.asset == room_tone.id)
        .expect("the fill is an ordinary media clip");
    assert_eq!(filled.timeline_start, TimeCode(30));
    assert_eq!(filled.source_range, TimeCode::ZERO..TimeCode(30));
    assert_eq!(filled.speed_percent, 100, "rule 44");
    assert_eq!(filled.audio_fade_in_frames, TimeCode::ZERO, "rule 95");
    assert_eq!(filled.audio_fade_out_frames, TimeCode::ZERO);
    assert!(filled.audio_gain_curve.is_none());
    // Rule 97's own assertion, taken from the committed document.
    assert_eq!(document.clip_duration(filled).unwrap(), TimeCode(30));
    assert_eq!(
        document.track_gaps(TrackId(1)),
        Some(Vec::new()),
        "{:?}",
        document.tracks[0].clips
    );

    // Rule 104: idempotent by construction. A filled gap is not a gap.
    let repeat = invoke_capability(&client, "plan_room_tone_fill", json!({"track": 1})).await;
    let body = repeat.structured_content.as_ref().unwrap();
    assert_eq!(repeat.is_error, Some(false), "{body}");
    assert_eq!(body["gaps"], json!([]), "{body}");
    assert_eq!(
        body["prepared_edit_plan"],
        serde_json::Value::Null,
        "{body}"
    );
    assert!(
        repeat.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("no leading or interior gap to fill"),
        "{repeat:?}"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// The pooled name of one asset, for AU5 §5.8's `"Room tone — {source}"` pin.
fn document_source_name(core: &Core, asset: AssetId) -> String {
    query_document(core)
        .media_pool
        .iter()
        .find(|candidate| candidate.id == asset)
        .expect("the source asset is pooled")
        .name
        .clone()
}

/// AU5 §5.3 rule 97 / §0 R96 / B6 — **the 25 fps arm, committed.**
///
/// A 25 fps project reading the 30 fps audio-only asset over a **7-frame gap**.
/// `map_frames(8, 30, 25) = round(40/6) = 7`, so source `0..8` is exact in
/// project *frames* and 640 sample frames short of what the gap demands,
/// because the mixer maps source samples to project samples one for one and
/// then stops. The planner must therefore take its tile from core's
/// **covering** range, which starts at a non-zero source frame; this lane
/// asserts the committed fill is exactly that range — the same shared helper
/// media's seam lane builds its reference from, so the two cannot disagree —
/// that it measures exactly the gap, that Core accepted it without a
/// `ClipOverlap`, and that **no residual gap is left behind**, which is the
/// only observable "the hole is closed" signal the product has.
#[tokio::test(flavor = "multi_thread")]
async fn au5_plan_room_tone_fill_commits_a_covering_tile_at_25_fps() {
    let generated = au5_repair_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    assert_eq!(asset.fps, Rational::new(30, 1).unwrap());
    let clip = |id: u64, at: i64| {
        let content = kinewright_core::ClipContent::Media;
        let source = TimeCode::ZERO..TimeCode(30);
        let mut clip = Clip::showing(ClipId(id), content, source, TimeCode(at));
        clip.asset = asset.id;
        clip
    };
    let document = Document {
        fps: Rational::new(25, 1).unwrap(),
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![clip(1, 0), clip(2, 32)],
        }],
        media_pool: vec![asset.clone()],
        duration: TimeCode(57),
        ..Document::default()
    };
    assert_eq!(
        document.track_gaps(TrackId(1)),
        Some(vec![TimeCode(25)..TimeCode(32)]),
        "30 source frames map to 25 project frames at 25 fps, so the gap is 25..32"
    );
    let expected = kinewright_core::covering_source_range_for_project_duration(
        TimeCode(7),
        asset.fps,
        document.fps,
        asset.duration,
        48_000,
    )
    .expect("a 7-frame gap has a covering range at 30 -> 25");
    assert_ne!(
        expected.start,
        TimeCode::ZERO,
        "R96: source 0..8 is exact in frames and short in samples, so phase 0 is not the answer"
    );

    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let planned = invoke_capability(
        &client,
        "plan_room_tone_fill",
        json!({"track": 1, "asset_id": asset.id.0}),
    )
    .await;
    let body = planned.structured_content.as_ref().unwrap();
    assert_eq!(planned.is_error, Some(false), "{body}");
    assert_eq!(
        body["gaps"],
        json!([{"start": 25, "end": 32, "tiles": 1, "skipped_reason": null}]),
        "{body}"
    );
    au5_commit_prepared(&client, body).await;

    let document = query_document(&core);
    let filled = document.tracks[0]
        .clips
        .iter()
        .find(|clip| clip.timeline_start == TimeCode(25))
        .expect("the fill lands at the gap start");
    assert_eq!(
        filled.source_range, expected,
        "the committed tile is core's covering range, phase and all"
    );
    assert_eq!(document.clip_duration(filled).unwrap(), TimeCode(7));
    assert_eq!(
        document.track_gaps(TrackId(1)),
        Some(Vec::new()),
        "no residual gap: {:?}",
        document.tracks[0].clips
    );
    println!(
        "AU5_ROOM_TONE_FILL_25FPS gap=7 source={}..{} covered_frames={}",
        expected.start.0,
        expected.end.0,
        expected.end.0 - expected.start.0
    );
    client.cancel().await.unwrap();
    server.shutdown();
}

/// Twenty seconds of 48 kHz stereo room tone — the same noise §3.11(a) uses,
/// long enough that an NTSC covering phase (around source frame 500) exists
/// inside it.
fn au5_long_room_tone_media() -> GeneratedMedia {
    au5_room_tone_media_of(960_000)
}

/// Forty seconds — **1 200 source frames at 30 fps**, the length pass-2
/// finding 1 showed the old four-frame shortfall bound could not tile at all.
///
/// At 30 -> 29.97 the tile that works is the map period's `0..1001`, so a
/// 1 200-frame asset has to step down 199 project frames to reach it. Against a
/// four-frame allowance it found no tile and skipped **every** gap on the
/// track; core's `longest_coverable_project_tile` finds it, and the lane below
/// is what says so.
fn au5_ntsc_long_room_tone_media() -> GeneratedMedia {
    au5_room_tone_media_of(1_920_000)
}

fn au5_room_tone_media_of(mono_samples: usize) -> GeneratedMedia {
    let mono = kinewright_media::test_support::pseudo_random_amplitude(mono_samples, 0.010);
    let stereo = mono
        .iter()
        .flat_map(|sample| [*sample, *sample])
        .collect::<Vec<_>>();
    GeneratedMedia::from_bytes(
        &format!("au5-room-tone-{mono_samples}"),
        "wav",
        &kinewright_media::test_support::wav_f32(&stereo, 48_000, 2),
    )
}

/// AU5 §5.3 / §0 R96, R119 — **the NTSC lane.**
///
/// A 30000/1001 project reading the 30 fps audio-only asset. This is the rate
/// pair the core review found the planner silently failing on: covering needs a
/// source start hundreds of frames in (at `D = 1` the phases that work are
/// around 499..501), and the helper's phase window was too narrow to reach
/// them, so **every** gap on an NTSC timeline was skipped. The agent half made
/// that invisible by `.ok()`ing the helper's error into one per-gap sentence
/// about exact source ranges; the reason now carries the error's own kind
/// (R119), and this lane asserts the fill really is proposed, really is core's
/// own covering range, and really closes the gap.
#[tokio::test(flavor = "multi_thread")]
async fn au5_plan_room_tone_fill_commits_a_covering_tile_at_29_97_fps() {
    let generated = au5_long_room_tone_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    assert_eq!(
        asset.duration,
        TimeCode(600),
        "20 s at the 30 fps audio grid"
    );
    let project_fps = Rational::new(30_000, 1_001).unwrap();
    let clip = |id: u64, at: i64| Clip {
        enabled: true,
        enabled_curve: None,
        id: ClipId(id),
        asset: asset.id,
        source_range: TimeCode::ZERO..TimeCode(30),
        content: kinewright_core::ClipContent::Media,
        timeline_start: TimeCode(at),
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: kinewright_core::BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    };
    let document = Document {
        fps: project_fps,
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![clip(1, 0), clip(2, 40)],
        }],
        media_pool: vec![asset.clone()],
        duration: TimeCode(70),
        ..Document::default()
    };
    assert_eq!(
        document.track_gaps(TrackId(1)),
        Some(vec![TimeCode(30)..TimeCode(40)]),
        "30 source frames map to 30 project frames at 29.97, so the gap is 30..40"
    );
    let expected = kinewright_core::covering_source_range_for_project_duration(
        TimeCode(10),
        asset.fps,
        project_fps,
        asset.duration,
        48_000,
    )
    .expect("core's widened phase window reaches an NTSC covering range");

    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let planned = invoke_capability(
        &client,
        "plan_room_tone_fill",
        json!({"track": 1, "asset_id": asset.id.0}),
    )
    .await;
    let body = planned.structured_content.as_ref().unwrap();
    assert_eq!(planned.is_error, Some(false), "{body}");
    assert_eq!(
        body["gaps"],
        json!([{"start": 30, "end": 40, "tiles": 1, "skipped_reason": null}]),
        "an NTSC project must get a fill, not a per-gap reason: {body}"
    );
    au5_commit_prepared(&client, body).await;

    let document = query_document(&core);
    let filled = document.tracks[0]
        .clips
        .iter()
        .find(|clip| clip.timeline_start == TimeCode(30))
        .expect("the fill lands at the gap start");
    assert_eq!(filled.source_range, expected);
    assert_eq!(document.clip_duration(filled).unwrap(), TimeCode(10));
    assert_eq!(
        document.track_gaps(TrackId(1)),
        Some(Vec::new()),
        "no residual gap: {:?}",
        document.tracks[0].clips
    );
    println!(
        "AU5_ROOM_TONE_FILL_29_97FPS gap=10 source={}..{}",
        expected.start.0, expected.end.0
    );
    client.cancel().await.unwrap();
    server.shutdown();
}

/// AU5 §0 R119 / pass-2 finding 1 — **the length the four-frame bound could not
/// tile.**
///
/// A 1 200-source-frame (40 s) room tone in a 29.97 project. Its own mapped
/// length is 1 199 project frames, and the only span it can cover is the map
/// period's 1 000 — so the tiler has to step down **199** frames to find it.
/// The agent's former `ROOM_TONE_MAX_TILE_SHORTFALL_FRAMES = 4` gave up at
/// step 4 and therefore skipped *every* gap on the track, which is the exact
/// user-visible failure R96 was written to close, relocated from core's phase
/// window into the agent's own constant. Core's
/// `longest_coverable_project_tile` owns the search now and the constant is
/// gone; this lane is what proves it, end to end and committed.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines, reason = "one project written out in full")]
async fn au5_plan_room_tone_fill_tiles_a_1200_frame_asset_at_29_97_fps() {
    let generated = au5_ntsc_long_room_tone_media();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(generated.path()).unwrap();
    assert_eq!(
        asset.duration,
        TimeCode(1_200),
        "40 s at the 30 fps audio grid"
    );
    let project_fps = Rational::new(30_000, 1_001).unwrap();
    let (tile, source) = kinewright_core::longest_coverable_project_tile(
        asset.duration,
        asset.fps,
        project_fps,
        48_000,
        TimeCode(1_199),
    )
    .expect("core's search finds the map period's tile");
    let mapped = kinewright_core::map_source_range_to_project(
        TimeCode::ZERO..asset.duration,
        asset.fps,
        project_fps,
    )
    .unwrap();
    assert!(
        mapped.0 - tile.0 > 4,
        "this lane is only meaningful if the step-down exceeds the deleted bound: \
         mapped={mapped:?} tile={tile:?}"
    );
    println!(
        "AU5_ROOM_TONE_FILL_NTSC_1200 mapped={} tile={} step={} source={}..{}",
        mapped.0,
        tile.0,
        mapped.0 - tile.0,
        source.start.0,
        source.end.0
    );

    let clip = |id: u64, at: i64| Clip {
        enabled: true,
        enabled_curve: None,
        id: ClipId(id),
        asset: asset.id,
        source_range: TimeCode::ZERO..TimeCode(30),
        content: kinewright_core::ClipContent::Media,
        timeline_start: TimeCode(at),
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: kinewright_core::BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    };
    let document = Document {
        fps: project_fps,
        tracks: vec![Track {
            id: TrackId(1),
            kind: TrackKind::Audio,
            name: None,
            sync_lock: true,
            clips: vec![clip(1, 0), clip(2, 40)],
        }],
        media_pool: vec![asset.clone()],
        duration: TimeCode(70),
        ..Document::default()
    };
    assert_eq!(
        document.track_gaps(TrackId(1)),
        Some(vec![TimeCode(30)..TimeCode(40)])
    );

    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let planned = invoke_capability(
        &client,
        "plan_room_tone_fill",
        json!({"track": 1, "asset_id": asset.id.0}),
    )
    .await;
    let body = planned.structured_content.as_ref().unwrap();
    assert_eq!(planned.is_error, Some(false), "{body}");
    assert_eq!(
        body["gaps"],
        json!([{"start": 30, "end": 40, "tiles": 1, "skipped_reason": null}]),
        "a 40 s NTSC capture must fill, not skip every gap on the track: {body}"
    );
    au5_commit_prepared(&client, body).await;
    let document = query_document(&core);
    assert_eq!(
        document.track_gaps(TrackId(1)),
        Some(Vec::new()),
        "no residual gap: {:?}",
        document.tracks[0].clips
    );
    client.cancel().await.unwrap();
    server.shutdown();
}

use kinewright_core::au6_scenarios::{
    AU6_A_BED_TRACK, AU6_A_DUCK_ATTACK_MS, AU6_A_DUCK_DEPTH_TENTH_DB, AU6_A_DUCK_HOLD_MS,
    AU6_A_DUCK_RELEASE_MS, AU6_A_VOICE_A_TRACK, AU6_A_VOICE_B_TRACK, AU6_B_VOICE_A_TRACK,
    AU6_B_VOICE_B_TRACK, AU6_C_DIALOGUE_ASSET, AU6_C_DIALOGUE_TRACK, AU6_C_LEARN_SOURCE_RANGE,
    AU6_C_RIGHT_CLIP_ID, AU6_SOURCE_FPS, Au6Scenario, au6_c_canonical_operations_with_room_tone,
    au6_c_gap_operations, au6_canonical_operations, au6_spec,
};
use kinewright_media::au6_sources::{au6_scenario_sources, au6_stamp_on_project_grid};

const AU6_DUCKING_ALREADY_RIDDEN_REFUSAL: &str =
    "already carries a gain curve; clear it or pass replace: true";
const AU6_CLIP_FADES_NOTHING_TO_PROPOSE: &str = "nothing to propose";
const AU6_ROOM_TONE_NO_ASSET_REFUSAL: &str =
    "the project has no registered room-tone asset; capture one with capture_room_tone first";
const AU6_REPAIR_ALREADY_REPAIRED_REFUSAL: &str = "already carries an AU5 repair prefix";

struct Au6AgentScene {
    _media: Vec<GeneratedMedia>,
    document: Document,
}

/// Probe the scenario sources on the **same** engine the MCP server will
/// use. `FfmpegMediaEngine::probe` allocates `next_asset_id`; a throwaway
/// engine would leave the server's counter at 1 and `capture_room_tone`'s
/// `AddAsset` would collide with the dialogue asset.
fn au6_agent_scene(
    engine: &kinewright_media::SessionMedia,
    scenario: Au6Scenario,
) -> Au6AgentScene {
    let spec = au6_spec(scenario);
    let generated = au6_scenario_sources(scenario);
    let fps = Rational::new(AU6_SOURCE_FPS, 1).expect("25 fps");
    let media_pool = generated
        .iter()
        .zip(spec.tracks)
        .map(|(generated, track)| {
            let probed = engine
                .probe(generated.path())
                .unwrap_or_else(|error| panic!("probe {}: {error}", generated.path().display()));
            let mut stamped =
                au6_stamp_on_project_grid(probed, fps, TimeCode(i64::from(spec.asset_frames)));
            stamped.id = kinewright_core::AssetId(track.track.0);
            stamped
        })
        .collect::<Vec<_>>();
    let tracks = spec
        .tracks
        .iter()
        .map(|track| Track {
            id: track.track,
            kind: track.kind,
            name: None,
            sync_lock: track.sync_lock,
            clips: spec
                .clips
                .iter()
                .filter(|clip| clip.track == track.track)
                .map(|clip| Clip {
                    enabled: true,
                    enabled_curve: None,
                    id: clip.clip,
                    asset: clip.asset,
                    source_range: clip.range(),
                    content: kinewright_core::ClipContent::Media,
                    timeline_start: clip.start,
                    effects: Vec::new(),
                    transition_in: None,
                    link: None,
                    picture_only: false,
                    audio_gain_tenth_db: 0,
                    audio_fade_in_frames: TimeCode::ZERO,
                    audio_fade_out_frames: TimeCode::ZERO,
                    speed_percent: 100,
                    audio_gain_curve: None,
                    blend_mode: kinewright_core::BlendMode::Normal,
                    track_matte: None,
                    parent: None,
                    time_remap: None,
                })
                .collect(),
        })
        .collect();
    let mut document = Document {
        tracks,
        media_pool,
        fps,
        resolution: (
            kinewright_core::au6_scenarios::AU6_SOURCE_WIDTH,
            kinewright_core::au6_scenarios::AU6_SOURCE_HEIGHT,
        ),
        duration: TimeCode(i64::from(spec.frames)),
        ..Document::default()
    };
    if scenario == Au6Scenario::Multicam {
        document
            .catalog
            .sync_groups
            .push(kinewright_core::au6_scenarios::au6_d_sync_group(
                kinewright_core::au6_scenarios::AU6_D_ANGLE_ASSETS,
            ));
    }
    document
        .validate()
        .unwrap_or_else(|error| panic!("{scenario:?}: {error}"));
    Au6AgentScene {
        _media: generated,
        document,
    }
}

fn au6_ops_json(operations: &[Operation]) -> serde_json::Value {
    serde_json::to_value(operations).expect("AU6 operations serialize")
}

fn au6_mix_and_bus_ops(scenario: Au6Scenario) -> Vec<Operation> {
    au6_canonical_operations(scenario)
        .into_iter()
        .filter(|operation| {
            matches!(
                operation,
                Operation::SetTrackMix { .. } | Operation::UpsertAudioBus { .. }
            )
        })
        .collect()
}

async fn au6_commit_ops(
    client: &RunningService<RoleClient, ()>,
    revision: u64,
    operations: &[Operation],
) -> u64 {
    let prepared = prepare_plan(client, revision, au6_ops_json(operations)).await;
    assert_eq!(
        prepared.is_error,
        Some(false),
        "{:?} {}",
        prepared.structured_content,
        au6_error_text(&prepared)
    );
    let committed = client
        .call_tool(commit_request(revision, &prepared))
        .await
        .unwrap();
    assert_eq!(
        committed.is_error,
        Some(false),
        "{:?} {}",
        committed.structured_content,
        au6_error_text(&committed)
    );
    revision + 1
}

/// `DeleteClip` in a prepared batch raises `apply_edit_plan`'s destructive
/// confirmation (`plan_confirmation_description`). (c)'s gap commit and (d)'s
/// angle cuts both delete clips; the approval loop has to run beside the
/// commit, AU5/CC7's shape.
async fn au6_commit_ops_approved(
    client: &RunningService<RoleClient, ()>,
    confirmations: kinewright_agent::ConfirmationBroker,
    revision: u64,
    operations: &[Operation],
) -> u64 {
    let approvals = cc7_approve_confirmations(confirmations, "apply_edit_plan");
    let revision = au6_commit_ops(client, revision, operations).await;
    approvals.assert_approved_and_stop("apply_edit_plan");
    revision
}

fn au6_error_text(result: &CallToolResult) -> String {
    result.content[0].as_text().unwrap().text.clone()
}

async fn au6_decide_capture(broker: kinewright_agent::ConfirmationBroker, approve: bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(request) = broker
            .pending_requests()
            .into_iter()
            .find(|request| request.tool_name == "capture_room_tone")
        {
            if approve {
                assert!(broker.approve(request.id));
            } else {
                assert!(broker.reject(request.id, "not this take"));
            }
            return;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "capture_room_tone must publish a confirmation before it writes a byte"
        );
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(clippy::too_many_lines)]
async fn au6_a1_the_interview_ducks_the_bed_and_matches_the_voices() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let scene = au6_agent_scene(media.as_ref(), Au6Scenario::Interview);
    let core = Core::for_test(scene.document.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let levels = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(
        levels.is_error,
        Some(false),
        "{:?}",
        levels.structured_content
    );
    if let Some(body) = levels.structured_content.as_ref() {
        assert_ne!(body["applied"], true, "{body}");
    }

    let canonical = au6_canonical_operations(Au6Scenario::Interview);
    let _revision = au6_commit_ops(&client, 0, &au6_mix_and_bus_ops(Au6Scenario::Interview)).await;

    let planned = au5_invoke_when_silence_is_ready(
        &client,
        "plan_audio_ducking",
        json!({
            "music_track": AU6_A_BED_TRACK.0,
            "dialogue_tracks": [AU6_A_VOICE_A_TRACK.0, AU6_A_VOICE_B_TRACK.0],
            "depth_tenth_db": AU6_A_DUCK_DEPTH_TENTH_DB,
            "attack_milliseconds": AU6_A_DUCK_ATTACK_MS,
            "hold_milliseconds": AU6_A_DUCK_HOLD_MS,
            "release_milliseconds": AU6_A_DUCK_RELEASE_MS,
        }),
    )
    .await;
    let body = planned.structured_content.as_ref().unwrap();
    assert_eq!(planned.is_error, Some(false), "{body}");
    au5_commit_prepared(&client, body).await;

    let after = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(after.is_error, Some(false));
    let qc = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"expected_revision": cc7_revision(&client).await}),
    )
    .await;
    assert_eq!(qc.is_error, Some(false), "{:?}", qc.structured_content);
    let revision = cc7_revision(&client).await;
    cc7_assert_stale_revision(
        &client,
        "get_audio_qc",
        json!({"expected_revision": revision + 3}),
        revision,
        revision + 3,
    )
    .await;

    let refused = au5_invoke_when_silence_is_ready(
        &client,
        "plan_audio_ducking",
        json!({
            "music_track": AU6_A_BED_TRACK.0,
            "dialogue_tracks": [AU6_A_VOICE_A_TRACK.0, AU6_A_VOICE_B_TRACK.0],
        }),
    )
    .await;
    assert_eq!(refused.is_error, Some(true));
    assert!(
        au6_error_text(&refused).contains(AU6_DUCKING_ALREADY_RIDDEN_REFUSAL),
        "{}",
        au6_error_text(&refused)
    );

    let mut expected = scene.document.clone();
    apply_batch(&mut expected, &canonical).expect("canonical (a)");
    assert_eq!(query_document(&core), expected);
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(clippy::too_many_lines)]
async fn au6_a2_the_podcast_chain_matches_the_voices_and_tames_the_ride() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let scene = au6_agent_scene(media.as_ref(), Au6Scenario::Podcast);
    let core = Core::for_test(scene.document.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let before = query_document(&core);
    let schema = client
        .call_tool(
            CallToolRequestParams::new("invoke_capability").with_arguments(
                json!({
                    "name": "plan_audio_normalization",
                    "arguments": {"profile": "source_master"}
                })
                .as_object()
                .unwrap()
                .clone(),
            ),
        )
        .await;
    let schema_text = match &schema {
        Ok(result) => au6_error_text(result),
        Err(error) => error.to_string(),
    };
    assert!(
        schema_text.contains("track_ids") || schema_text.contains("missing field"),
        "{schema_text}"
    );
    if let Ok(result) = &schema {
        assert_eq!(result.is_error, Some(true));
    }
    assert_eq!(query_document(&core), before);

    let ebu = invoke_capability(
        &client,
        "plan_audio_normalization",
        json!({
            "track_ids": [AU6_B_VOICE_A_TRACK.0, AU6_B_VOICE_B_TRACK.0],
            "target_lufs_hundredths": -2300
        }),
    )
    .await;
    assert_eq!(
        ebu.is_error,
        Some(false),
        "{:?} {}",
        ebu.structured_content,
        au6_error_text(&ebu)
    );
    if let Some(body) = ebu.structured_content.as_ref() {
        assert_ne!(
            body["applied"], true,
            "plan_audio_normalization must not apply: {body}"
        );
    }
    let streaming = invoke_capability(
        &client,
        "plan_audio_normalization",
        json!({
            "track_ids": [AU6_B_VOICE_A_TRACK.0, AU6_B_VOICE_B_TRACK.0],
            "target_lufs_hundredths": -1400
        }),
    )
    .await;
    assert_eq!(
        streaming.is_error,
        Some(false),
        "{}",
        au6_error_text(&streaming)
    );
    assert_eq!(query_document(&core), before);

    let _mix_revision =
        au6_commit_ops(&client, 0, &au6_mix_and_bus_ops(Au6Scenario::Podcast)).await;

    let fades = au5_invoke_when_silence_is_ready(
        &client,
        "plan_clip_fades",
        json!({"tracks": [AU6_B_VOICE_A_TRACK.0, AU6_B_VOICE_B_TRACK.0]}),
    )
    .await;
    let fade_body = fades.structured_content.as_ref().unwrap();
    assert_eq!(fades.is_error, Some(false), "{fade_body}");
    au5_commit_prepared(&client, fade_body).await;
    let revision = cc7_revision(&client).await;
    let levels = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(levels.is_error, Some(false));
    let qc = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"expected_revision": revision}),
    )
    .await;
    assert_eq!(qc.is_error, Some(false), "{:?}", qc.structured_content);
    cc7_assert_stale_revision(
        &client,
        "get_audio_qc",
        json!({"expected_revision": revision + 5}),
        revision,
        revision + 5,
    )
    .await;

    let mut expected = scene.document.clone();
    apply_batch(
        &mut expected,
        &au6_canonical_operations(Au6Scenario::Podcast),
    )
    .expect("canonical (b)");
    assert_eq!(query_document(&core), expected);

    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(clippy::too_many_lines)]
async fn au6_a3_the_location_dialogue_is_repaired_and_its_gap_filled() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let scene = au6_agent_scene(media.as_ref(), Au6Scenario::LocationDialogue);
    let core = Core::for_test(scene.document.clone()).unwrap();
    let project = kinewright_media::test_support::TempDirectory::new("au6-a3");
    let handle = Arc::new(std::sync::RwLock::new(Some(
        project.path("show.kinewright"),
    )));
    let server = McpServer::start_isolated_with_exporter_and_project_path(
        core.clone(),
        media.clone(),
        media.clone(),
        media.clone(),
        Arc::clone(&handle),
    )
    .unwrap();
    let confirmations = server.confirmations();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let no_asset = invoke_capability(
        &client,
        "plan_room_tone_fill",
        json!({"track": AU6_C_DIALOGUE_TRACK.0}),
    )
    .await;
    assert_eq!(no_asset.is_error, Some(true));
    assert!(
        au6_error_text(&no_asset).contains(AU6_ROOM_TONE_NO_ASSET_REFUSAL),
        "{}",
        au6_error_text(&no_asset)
    );

    let revision = au6_commit_ops_approved(
        &client,
        confirmations.clone(),
        0,
        &au6_c_gap_operations(AU6_C_RIGHT_CLIP_ID),
    )
    .await;

    let capture = json!({
        "expected_revision": revision,
        "asset_id": 1,
        "source_start_frame": AU6_C_LEARN_SOURCE_RANGE.start.0,
        "source_end_frame": AU6_C_LEARN_SOURCE_RANGE.end.0
    });
    let (refused, ()) = tokio::join!(
        invoke_capability(&client, "capture_room_tone", capture.clone()),
        au6_decide_capture(confirmations.clone(), false),
    );
    assert_eq!(refused.is_error, Some(true));
    assert_eq!(
        refused.structured_content.as_ref().unwrap()["code"],
        "capture_refused"
    );

    let approvals = cc7_approve_confirmations(confirmations.clone(), "capture_room_tone");
    let captured = au5_invoke_when_silence_is_ready(&client, "capture_room_tone", capture).await;
    approvals.assert_approved_and_stop("capture_room_tone");
    assert_eq!(
        captured.is_error,
        Some(false),
        "{:?} {}",
        captured.structured_content,
        au6_error_text(&captured)
    );
    assert_eq!(cc7_revision(&client).await, revision + 1);

    let fill = au5_invoke_when_silence_is_ready(
        &client,
        "plan_room_tone_fill",
        json!({"track": AU6_C_DIALOGUE_TRACK.0}),
    )
    .await;
    let fill_body = fill.structured_content.as_ref().unwrap();
    assert_eq!(fill.is_error, Some(false), "{fill_body}");
    au5_commit_prepared(&client, fill_body).await;

    let before = invoke_capability(
        &client,
        "get_audio_repair",
        json!({"expected_revision": cc7_revision(&client).await}),
    )
    .await;
    assert_eq!(
        before.is_error,
        Some(false),
        "{:?}",
        before.structured_content
    );

    let planned = au5_invoke_when_silence_is_ready(
        &client,
        "plan_dialogue_repair",
        json!({"tracks": [AU6_C_DIALOGUE_TRACK.0]}),
    )
    .await;
    let repair_body = planned.structured_content.as_ref().unwrap();
    assert_eq!(planned.is_error, Some(false), "{repair_body}");
    au5_commit_prepared(&client, repair_body).await;

    let after = invoke_capability(
        &client,
        "get_audio_repair",
        json!({"expected_revision": cc7_revision(&client).await}),
    )
    .await;
    assert_eq!(
        after.is_error,
        Some(false),
        "{:?}",
        after.structured_content
    );

    let revision = cc7_revision(&client).await;
    cc7_assert_stale_revision(
        &client,
        "get_audio_repair",
        json!({"expected_revision": revision + 7}),
        revision,
        revision + 7,
    )
    .await;

    let already = au5_invoke_when_silence_is_ready(
        &client,
        "plan_dialogue_repair",
        json!({"tracks": [AU6_C_DIALOGUE_TRACK.0]}),
    )
    .await;
    assert_eq!(already.is_error, Some(true));
    assert!(
        au6_error_text(&already).contains(AU6_REPAIR_ALREADY_REPAIRED_REFUSAL),
        "{}",
        au6_error_text(&already)
    );

    let conflict = invoke_capability(
        &client,
        "capture_room_tone",
        json!({
            "expected_revision": 999,
            "asset_id": 1,
            "source_start_frame": AU6_C_LEARN_SOURCE_RANGE.start.0,
            "source_end_frame": AU6_C_LEARN_SOURCE_RANGE.end.0
        }),
    )
    .await;
    assert_eq!(conflict.is_error, Some(true));
    assert_eq!(
        conflict.structured_content.as_ref().unwrap()["code"],
        "revision_conflict"
    );

    let unknown = invoke_capability(
        &client,
        "capture_room_tone",
        json!({
            "expected_revision": cc7_revision(&client).await,
            "asset_id": 99,
            "source_start_frame": 0,
            "source_end_frame": 10
        }),
    )
    .await;
    assert_eq!(unknown.is_error, Some(true));
    assert_eq!(
        unknown.structured_content.as_ref().unwrap()["code"],
        "unknown_asset"
    );

    let inverted = invoke_capability(
        &client,
        "capture_room_tone",
        json!({
            "expected_revision": cc7_revision(&client).await,
            "asset_id": 1,
            "source_start_frame": 10,
            "source_end_frame": 10
        }),
    )
    .await;
    assert_eq!(inverted.is_error, Some(true));
    assert_eq!(
        inverted.structured_content.as_ref().unwrap()["code"],
        "invalid_source_range"
    );

    let past_end = invoke_capability(
        &client,
        "capture_room_tone",
        json!({
            "expected_revision": cc7_revision(&client).await,
            "asset_id": 1,
            "source_start_frame": 0,
            "source_end_frame": 2000
        }),
    )
    .await;
    assert_eq!(past_end.is_error, Some(true));
    assert_eq!(
        past_end.structured_content.as_ref().unwrap()["code"],
        "invalid_source_range"
    );

    let committed = query_document(&core);
    let room_tone = committed
        .media_pool
        .iter()
        .find(|asset| asset.id != AU6_C_DIALOGUE_ASSET)
        .expect("capture_room_tone registered exactly one new asset")
        .clone();
    let mut expected = scene.document.clone();
    apply_batch(
        &mut expected,
        &[Operation::AddAsset {
            asset: room_tone.clone(),
        }],
    )
    .expect("the capture's own AddAsset");
    apply_batch(
        &mut expected,
        &au6_c_canonical_operations_with_room_tone(room_tone.id),
    )
    .expect("canonical (c)");
    assert_eq!(committed, expected);

    client.cancel().await.unwrap();
    server.shutdown();

    let unsaved = Core::for_test(scene.document.clone()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(unsaved, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let unsaved_capture = invoke_capability(
        &client,
        "capture_room_tone",
        json!({
            "expected_revision": 0,
            "asset_id": 1,
            "source_start_frame": AU6_C_LEARN_SOURCE_RANGE.start.0,
            "source_end_frame": AU6_C_LEARN_SOURCE_RANGE.end.0
        }),
    )
    .await;
    assert_eq!(unsaved_capture.is_error, Some(true));
    assert_eq!(
        unsaved_capture.structured_content.as_ref().unwrap()["code"],
        "project_not_saved"
    );
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
async fn au6_a4_the_multicam_cuts_leave_the_master_audio_untouched() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let scene = au6_agent_scene(media.as_ref(), Au6Scenario::Multicam);
    let core = Core::for_test(scene.document.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let revision = au6_commit_ops_approved(
        &client,
        server.confirmations(),
        0,
        &au6_canonical_operations(Au6Scenario::Multicam),
    )
    .await;
    let levels = invoke_capability(&client, "get_audio_levels", json!({})).await;
    assert_eq!(levels.is_error, Some(false));
    let qc = invoke_capability(
        &client,
        "get_audio_qc",
        json!({"expected_revision": revision}),
    )
    .await;
    assert_eq!(qc.is_error, Some(false), "{:?}", qc.structured_content);
    cc7_assert_stale_revision(
        &client,
        "get_audio_qc",
        json!({"expected_revision": revision + 3}),
        revision,
        revision + 3,
    )
    .await;
    let mut expected = scene.document.clone();
    apply_batch(
        &mut expected,
        &au6_canonical_operations(Au6Scenario::Multicam),
    )
    .expect("canonical (d)");
    assert_eq!(query_document(&core), expected);
    client.cancel().await.unwrap();
    server.shutdown();
}

async fn au6_queue_and_poll(
    client: &RunningService<RoleClient, ()>,
    revision: u64,
    profile: &str,
    directory: &std::path::Path,
    await_complete: bool,
) -> serde_json::Value {
    let output = directory.join(format!("{profile}.mp4"));
    let queued = invoke_capability(
        client,
        "queue_export",
        json!({
            "expected_revision": revision,
            "output_path": output,
            "profile": profile,
            "normalize_loudness": true
        }),
    )
    .await;
    assert_eq!(
        queued.is_error,
        Some(false),
        "{:?}",
        queued.structured_content
    );
    let job = queued.structured_content.as_ref().unwrap()["job"].clone();
    assert_eq!(job["profile"], profile);
    if !await_complete {
        return job;
    }
    let deadline = std::time::Instant::now() + Duration::from_secs(180);
    loop {
        let jobs = invoke_capability(client, "get_export_jobs", json!({})).await;
        let record = jobs.structured_content.as_ref().unwrap()["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == job["id"])
            .cloned()
            .expect("the queued job is listed");
        if matches!(
            record["state"].as_str(),
            Some("completed" | "failed" | "cancelled")
        ) {
            return record;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the export never settled: {record}"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
async fn au6_a5a_the_delivery_lands_on_the_ebu_r128_target() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let scene = au6_agent_scene(media.as_ref(), Au6Scenario::Interview);
    let core = Core::for_test(scene.document.clone()).unwrap();
    let server =
        McpServer::start_with_exporter(core.clone(), media.clone(), media.clone(), media.clone())
            .unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let revision = au6_commit_ops(
        &client,
        0,
        &au6_canonical_operations(Au6Scenario::Interview),
    )
    .await;
    let directory = std::env::temp_dir().join(format!(
        "kinewright-au6-a5a-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let record = au6_queue_and_poll(&client, revision, "source_master", &directory, true).await;
    assert_eq!(record["state"], "completed", "{record}");
    assert_eq!(record["audio_report"]["limiter_passes"], 1, "{record}");
    assert_eq!(
        record["audio_verification"]["technical_pass"], true,
        "{record}"
    );
    client.cancel().await.unwrap();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test(flavor = "multi_thread")]
async fn au6_a5b_the_streaming_target_is_reachable_by_the_agent() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let scene = au6_agent_scene(media.as_ref(), Au6Scenario::Interview);
    let core = Core::for_test(scene.document.clone()).unwrap();
    let server =
        McpServer::start_with_exporter(core.clone(), media.clone(), media.clone(), media.clone())
            .unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let revision = au6_commit_ops(
        &client,
        0,
        &au6_canonical_operations(Au6Scenario::Interview),
    )
    .await;
    let profiles = invoke_capability(&client, "get_delivery_profiles", json!({})).await;
    let youtube = profiles.structured_content.as_ref().unwrap()["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|profile| profile["id"] == "youtube_1080p")
        .cloned()
        .expect("youtube_1080p is published");
    assert_eq!(
        youtube["loudness_target"]["integrated_lufs_hundredths"],
        -1400
    );
    assert_eq!(
        youtube["loudness_target"]["true_peak_ceiling_dbtp_hundredths"],
        -100
    );
    assert_eq!(
        youtube["resolution"],
        json!({"width": 1920, "height": 1080})
    );

    let directory = std::env::temp_dir().join(format!(
        "kinewright-au6-a5b-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&directory);
    std::fs::create_dir_all(&directory).unwrap();
    let job = au6_queue_and_poll(&client, revision, "youtube1080p", &directory, false).await;
    assert_eq!(job["profile"], "youtube1080p");
    assert!(
        matches!(job["state"].as_str(), Some("queued" | "running")),
        "{job}"
    );
    let listed = invoke_capability(&client, "get_export_jobs", json!({})).await;
    assert!(
        listed.structured_content.as_ref().unwrap()["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == job["id"] && entry["profile"] == "youtube1080p")
    );
    let cancelled = invoke_capability(&client, "cancel_export", json!({"job_id": job["id"]})).await;
    assert_eq!(
        cancelled.is_error,
        Some(false),
        "{:?}",
        cancelled.structured_content
    );
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let jobs = invoke_capability(&client, "get_export_jobs", json!({})).await;
        let record = jobs.structured_content.as_ref().unwrap()["jobs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == job["id"])
            .cloned()
            .unwrap();
        if matches!(
            record["state"].as_str(),
            Some("cancelled" | "completed" | "failed")
        ) {
            assert_ne!(record["state"], "failed", "{record}");
            break;
        }
        assert!(std::time::Instant::now() < deadline, "{record}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    client.cancel().await.unwrap();
    server.shutdown();
    let _ = std::fs::remove_dir_all(&directory);
}

#[tokio::test(flavor = "multi_thread")]
async fn au6_b_a_clip_whose_head_window_is_silent_gets_no_fade() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let scene = au6_agent_scene(media.as_ref(), Au6Scenario::Podcast);
    let core = Core::for_test(scene.document).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let planned = au5_invoke_when_silence_is_ready(
        &client,
        "plan_clip_fades",
        json!({"tracks": [AU6_B_VOICE_A_TRACK.0]}),
    )
    .await;
    let text = au6_error_text(&planned);
    assert_eq!(planned.is_error, Some(false), "{text}");
    let body = planned.structured_content.as_ref().unwrap();
    assert!(
        text.contains(AU6_CLIP_FADES_NOTHING_TO_PROPOSE)
            || body["operations"].as_array().is_some_and(Vec::is_empty)
            || body["prepared_edit_plan"]["operations"]
                .as_array()
                .is_some_and(Vec::is_empty),
        "a silent head window must propose no fades: {body} {text}"
    );
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn au6_the_four_planners_prose_is_pinned_by_exact_string() {
    assert!(AU6_DUCKING_ALREADY_RIDDEN_REFUSAL.contains("replace: true"));
    assert_eq!(AU6_CLIP_FADES_NOTHING_TO_PROPOSE, "nothing to propose");
    assert!(AU6_ROOM_TONE_NO_ASSET_REFUSAL.contains("capture_room_tone"));
    assert!(AU6_REPAIR_ALREADY_REPAIRED_REFUSAL.contains("AU5 repair prefix"));
}

// ---------------------------------------------------------------------------
// IN1 §7 — the scripted agent tests.
//
// Every document below is built from a real IN1 §3 fixture through the
// ordinary probe path (§7 rule 2), and the one test §7 rules 3 and 4 name
// takes its typed error from a real managed decode over the live `Playback`.
// The four tests that exercise `resolve_incident`'s outcome verification need
// an *open* incident rather than a *decode*, so they open theirs by feeding
// `IncidentLog::observe` an observation built from the pinned §3 rule 5
// tuple — the same eight fields the decoder reports, with `observed` and
// `allowed` read from the core accessors rather than written out. No
// `Incident` is hand-built anywhere, and no `MediaError` is hand-constructed
// anywhere.
// ---------------------------------------------------------------------------

use kinewright_media::in1_sources::{In1Source, in1_source};

/// IN1 §3 rule 5 row 1: `in1_untagged.mp4`'s pinned probed tuple.
fn in1_untagged_mp4_probe() -> kinewright_core::ColorDescription {
    kinewright_core::ColorDescription {
        primaries: kinewright_core::ColorPrimaries::Unknown,
        transfer: kinewright_core::ColorTransfer::Unknown,
        matrix: kinewright_core::ColorMatrix::Unknown,
        range: kinewright_core::ColorRange::Unknown,
        white_point: kinewright_core::ColorWhitePoint::Unknown,
        bit_depth: kinewright_core::ColorBitDepth::Eight,
        confidence_basis_points: 2_000,
        provenance: kinewright_core::ColorProvenance::Inferred,
    }
}

/// IN1 §3 rule 5 row 2: `in1_tagged.mp4`'s pinned probed tuple, the twin that
/// proves the negative.
fn in1_tagged_mp4_probe() -> kinewright_core::ColorDescription {
    kinewright_core::ColorDescription {
        primaries: kinewright_core::ColorPrimaries::Bt709,
        transfer: kinewright_core::ColorTransfer::Bt709,
        matrix: kinewright_core::ColorMatrix::Bt709,
        range: kinewright_core::ColorRange::Limited,
        white_point: kinewright_core::ColorWhitePoint::Unknown,
        bit_depth: kinewright_core::ColorBitDepth::Eight,
        confidence_basis_points: 10_000,
        provenance: kinewright_core::ColorProvenance::StreamMetadata,
    }
}

/// IN1 §7 rule 2: the document every `in1_` test drives, built from the real
/// fixture through the ordinary probe path, so the asset carries §3 rule 5's
/// probed tuple and not one field of it is hand-written.
///
/// The asset id is **1**, because §9 clause 11's template pins `asset 1` and a
/// fresh [`FfmpegMediaEngine`] hands out asset ids from one; a second probe on
/// the same engine is asset 2, which is why the tagged twin gets its own.
///
/// The returned [`GeneratedMedia`] is the fixture's `Drop` guard (IN1 §3 rule
/// 11): hold it for as long as the document is in use, or the file is removed
/// from under the decoder.
fn in1_document(
    media: &kinewright_media::SessionMedia,
    source: In1Source,
) -> (GeneratedMedia, Document) {
    let generated = in1_source(source);
    let asset = media
        .probe(generated.path())
        .unwrap_or_else(|error| panic!("{} must probe: {error}", source.file_name()));
    (generated, single_clip_document(asset))
}

/// IN1 §7 rule 13: the deadline every `in1_` test that waits for a
/// `MediaEvent` uses, and the **only** one.
///
/// Ten seconds, against probe-2's recommended one, and the ruling's reason is
/// recorded here rather than in the report: a deadline of this kind is a hang
/// detector that fires only when the test has already failed, a cold Windows
/// CI runner loading the `FFmpeg` DLLs for its first decode is not bounded by a
/// warm Linux figure, and a tighter bound buys nothing on the passing path.
/// The measured figure — `Playback::set_document` to the first
/// `MediaEvent::Error`, five fresh engines on the lavapipe software lane, **max
/// 0.0754 s**, min 0.0602 s — is what the margin is measured against, not the
/// bound (IN1 §11.1).
const IN1_DECODE_EVENT_DEADLINE: Duration = Duration::from_secs(10);

/// IN1 §7 rule 14: the one wait every `in1_` test shares, in the shape of
/// [`au5_invoke_when_silence_is_ready`].
///
/// Drains `playback.events()` until a [`MediaEvent::Error`] arrives or
/// `deadline` expires; it never loops forever, and no test spells the loop
/// itself. On expiry it prints every event it did see, which `libtest`
/// replays with the caller's panic — so a hang is reported with the fixture
/// name from the caller and the event trail from here (rule 13).
///
/// `None` is a real answer rather than a failure: the tagged twin decodes, so
/// the negative half of §7 rule 3 is exactly this function returning `None`.
async fn in1_await_media_error(playback: &dyn Playback, deadline: Duration) -> Option<MediaError> {
    let events = playback.events();
    let expiry = std::time::Instant::now() + deadline;
    let mut seen: Vec<String> = Vec::new();
    loop {
        while let Ok(event) = events.try_recv() {
            if let MediaEvent::Error(error) | MediaEvent::StampedError(_, error) = event {
                return Some(error);
            }
            seen.push(format!("{event:?}"));
        }
        if std::time::Instant::now() >= expiry {
            println!("IN1: no MediaEvent::Error within {deadline:?}; events seen: {seen:?}");
            return None;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// The observation the managed decode of `in1_untagged.mp4` produces, with
/// every string from a core accessor (IN1 §2.3b rule 24).
fn in1_untagged_observation(revision: u64) -> kinewright_core::IncidentObservation {
    let error = kinewright_core::ColorSourceError::UnknownPrimaries;
    let incident = kinewright_core::SourceColorIncident::from_source_error(&error);
    kinewright_core::IncidentObservation {
        code: kinewright_core::IncidentCode::SourceColor(incident),
        subject: kinewright_core::IncidentSubject::Asset(AssetId(1)),
        observed: error.observed(),
        allowed: Some(error.allowed_values().to_owned()),
        evidence: kinewright_core::IncidentEvidence::SourceColor {
            probed: in1_untagged_mp4_probe(),
            assumption: None,
        },
        revision: kinewright_core::TimelineRevision(revision),
        name: None,
        transient: false,
    }
}

/// Open the fixture's incident in a server's own log and return its id.
fn in1_open_incident(server: &McpServer, revision: u64) -> u64 {
    let handle = server.incident_log_handle();
    let mut log = handle.write().unwrap();
    let kinewright_core::Observed::Opened(id) = log.observe(in1_untagged_observation(revision))
    else {
        panic!("a fresh log must open the fixture's incident");
    };
    id.0
}

/// The `set_asset_color_description` plan operation carried by an incident's
/// one recovery, in the compact `{"op": ...}` shape `prepare_edit_plan` takes.
fn in1_recovery_plan_operation(incident: &serde_json::Value) -> serde_json::Value {
    let recovery = &incident["recoveries"][0];
    assert_eq!(recovery["label"], "Assume Rec.709 for this source");
    let operation = &recovery["kind"]["operation"]["SetAssetColorDescription"];
    json!({
        "op": "set_asset_color_description",
        "asset": operation["asset"],
        "color_description": operation["color_description"],
    })
}

/// IN1 §7 rules 3 and 4 and §9 clauses 4(a) and 5: the untagged source opens
/// exactly one incident, and its correctly tagged twin opens none -- one test,
/// both fixtures, one log, one process, so an always-empty `get_incidents`
/// fails on the first half rather than passing the negative.
///
/// Both halves take their verdict from the **real** decoder over a live
/// `Playback`: `set_document` plus one `request_frame`, and **never** `play`
/// (§7 rule 3 -- probe-2 §R5.3 measured an ALSA `snd_pcm_pause` failure
/// arriving nondeterministically on a box with no audio device, and the two
/// calls are enough to produce the refusal). The typed error reaches the
/// shared log only through `IncidentObservation::from_media_error`;
/// hand-building a `MediaError::SourceColorForAsset` would let this test pass
/// with §4.2's plumbing entirely absent (§7 rule 4).
///
/// The twin is decoded on its **own** engine so that a second refusal still
/// queued from the untagged half -- `set_document` and `request_frame` each
/// present once, so the untagged half emits two -- can never be mistaken for
/// the twin's verdict. The log, the server, the client and the process are the
/// same ones, which is what rule 3 asks for.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn in1_the_untagged_source_opens_one_incident_and_the_tagged_twin_opens_none() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_untagged_fixture, document) = in1_document(&media, In1Source::UntaggedMp4);
    assert_eq!(
        document.media_pool[0].color_description,
        in1_untagged_mp4_probe(),
        "the fixture must probe IN1 §3 rule 5's tuple"
    );
    let core = Core::for_test(document.clone()).unwrap();
    let server = McpServer::start(core, media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    // The real managed decode: one document, one frame request, no `play`.
    media.set_document(Arc::new(document));
    media.request_frame(TimeCode::ZERO);
    let error = in1_await_media_error(media.as_ref(), IN1_DECODE_EVENT_DEADLINE)
        .await
        .unwrap_or_else(|| {
            panic!(
                "in1_untagged.mp4 must refuse its managed decode within \
                 {IN1_DECODE_EVENT_DEADLINE:?}; the events it did see are printed above"
            )
        });
    // `IN1b` §5.1 rule 12: the constructor is total, and the asset-scoped
    // refusal overrides the fallback subject with the asset it carries.
    let observation = kinewright_core::IncidentObservation::from_media_error(
        &error,
        kinewright_core::IncidentSubject::Project,
        kinewright_core::TimelineRevision(0),
    );
    let id = {
        let handle = server.incident_log_handle();
        let mut log = handle.write().unwrap();
        let kinewright_core::Observed::Opened(id) = log.observe(observation) else {
            panic!("a fresh log must open the fixture's incident");
        };
        id.0
    };

    let read = invoke_capability(&client, "get_incidents", json!({})).await;
    assert_eq!(read.is_error, Some(false));
    let payload = read.structured_content.as_ref().unwrap();
    assert_eq!(payload["timeline_revision"], 0);
    assert_eq!(payload["open_count"], 1);
    assert!(
        payload["next"]
            .as_str()
            .unwrap()
            .contains("resolve_incident at the same revision"),
        "{payload}"
    );
    let incidents = payload["incidents"].as_array().unwrap();
    assert_eq!(incidents.len(), 1, "{payload}");
    let incident = &incidents[0];
    assert_eq!(incident["id"], id);
    assert_eq!(incident["code"], "unknown_source_primaries");
    assert_eq!(incident["class"], "auto_apply");
    assert_eq!(incident["field"], "primaries");
    assert_eq!(incident["observed"], "unknown");
    assert_eq!(incident["severity"], "blocks");
    assert_eq!(incident["state"], "open");
    assert_eq!(incident["subject"]["asset"], 1);
    assert!(incident["count"].as_u64().unwrap() >= 1, "{incident}");
    let recoveries = incident["recoveries"].as_array().unwrap();
    assert_eq!(recoveries.len(), 1);
    assert!(
        recoveries[0]["kind"]["operation"]["SetAssetColorDescription"].is_object(),
        "{incident}"
    );

    // The tagged twin, decoded the same way and offered the same log.
    let twin = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_tagged_fixture, tagged) = in1_document(&twin, In1Source::TaggedMp4);
    assert_eq!(
        tagged.media_pool[0].color_description,
        in1_tagged_mp4_probe(),
        "the twin must probe IN1 §3 rule 5's second tuple"
    );
    twin.set_document(Arc::new(tagged));
    twin.request_frame(TimeCode::ZERO);
    assert!(
        in1_await_media_error(twin.as_ref(), IN1_DECODE_EVENT_DEADLINE)
            .await
            .is_none(),
        "in1_tagged.mp4 decodes managed and raises nothing at all"
    );
    assert!(
        twin.frames().try_recv().is_ok(),
        "the twin did not merely stay quiet: it produced a frame"
    );
    // And the fact behind IN1 §2.2 rule 6: the bare classifier refuses the
    // tagged twin on its unknown white point, which is why that code is not an
    // incident and why incidents are never raised by re-classifying an asset.
    let probed = in1_tagged_mp4_probe();
    assert_eq!(
        kinewright_core::classify_source_with_assumption(
            &probed,
            Some(kinewright_core::ColorSourceProfileAssumption::D65)
        ),
        Ok(kinewright_core::ColorSourceProfile::Rec709Video)
    );
    assert_eq!(
        kinewright_core::classify_source_with_assumption(&probed, None),
        Err(kinewright_core::ColorSourceError::UnknownWhitePoint)
    );

    let again = invoke_capability(&client, "get_incidents", json!({})).await;
    let payload = again.structured_content.as_ref().unwrap();
    let incidents = payload["incidents"].as_array().unwrap();
    assert_eq!(incidents.len(), 1, "the tagged twin opens no incident");
    assert_eq!(incidents[0]["id"], id, "and no new id");

    client.cancel().await.unwrap();
    server.shutdown();
}

/// IN1 §7 rule 5: the agent applies the incident's own recovery through the
/// ordinary edit path, then records the outcome.
#[tokio::test(flavor = "multi_thread")]
async fn in1_the_agent_applies_the_recovery_and_records_the_outcome() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_fixture, document) = in1_document(&media, In1Source::UntaggedMp4);
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let id = in1_open_incident(&server, 0);
    let read = invoke_capability(&client, "get_incidents", json!({"expected_revision": 0})).await;
    let payload = read.structured_content.as_ref().unwrap();
    let operation = in1_recovery_plan_operation(&payload["incidents"][0]);

    let prepared = prepare_plan(&client, 0, json!([operation])).await;
    assert_eq!(prepared.is_error, Some(false));
    let committed = client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));

    // The revision advanced and the asset reads IN1 §3 rule 8's tuple.
    let document = query_document(&core);
    let asset = &document.media_pool[0];
    assert_eq!(
        asset.color_description,
        kinewright_core::recovery_description(&in1_untagged_mp4_probe())
    );
    assert_eq!(asset.assumed_from.as_ref(), Some(&in1_untagged_mp4_probe()));
    assert_eq!(
        asset.color_description.provenance,
        kinewright_core::ColorProvenance::AgentAssumption
    );
    assert_eq!(asset.color_description.confidence_basis_points, 10_000);

    let recorded = invoke_capability(
        &client,
        "resolve_incident",
        json!({"incident_id": id, "expected_revision": 1, "outcome": "applied"}),
    )
    .await;
    assert_eq!(recorded.is_error, Some(false), "{recorded:?}");

    let after =
        invoke_capability(&client, "get_incidents", json!({"include_resolved": true})).await;
    let payload = after.structured_content.as_ref().unwrap();
    assert_eq!(payload["open_count"], 0);
    let incident = &payload["incidents"][0];
    assert_eq!(incident["state"], "resolved");
    assert_eq!(incident["outcome"], "applied");
    // The resolving call is the one tool call this slice can honestly count.
    assert_eq!(incident["telemetry"]["tool_calls"], 1);
    // A resolved incident is filtered out of the default read.
    let open_only = invoke_capability(&client, "get_incidents", json!({})).await;
    let payload = open_only.structured_content.as_ref().unwrap();
    assert_eq!(payload["incidents"].as_array().unwrap().len(), 0);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// IN1 §6.3 rule 15 and §7 rule 6: a stale `resolve_incident` is refused and
/// changes nothing, in the shape of `cc7_assert_stale_revision`.
#[tokio::test(flavor = "multi_thread")]
async fn in1_a_stale_resolve_is_refused_and_changes_nothing() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_fixture, document) = in1_document(&media, In1Source::UntaggedMp4);
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let id = in1_open_incident(&server, 0);
    let before = query_document(&core);

    let stale = invoke_capability(
        &client,
        "resolve_incident",
        json!({"incident_id": id, "expected_revision": 3, "outcome": "explained"}),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));
    assert!(
        stale.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("timeline revision conflict: expected 3, actual 0"),
        "{stale:?}"
    );

    // The log is unchanged and the document is unchanged.
    let read = invoke_capability(&client, "get_incidents", json!({})).await;
    let payload = read.structured_content.as_ref().unwrap();
    assert_eq!(payload["open_count"], 1);
    assert_eq!(payload["incidents"][0]["state"], "open");
    assert_eq!(query_document(&core), before);

    // The read side is gated by the same refusal.
    let stale_read =
        invoke_capability(&client, "get_incidents", json!({"expected_revision": 9})).await;
    assert_eq!(stale_read.is_error, Some(true));
    assert!(
        stale_read.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("timeline revision conflict: expected 9, actual 0")
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// IN1 §7 rule 7 and §9 clause 8: the revert restores the probed description
/// byte for byte, provenance included, and clears the record.
#[tokio::test(flavor = "multi_thread")]
async fn in1_the_revert_restores_the_probed_description_and_clears_the_record() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_fixture, document) = in1_document(&media, In1Source::UntaggedMp4);
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let id = in1_open_incident(&server, 0);
    let read = invoke_capability(&client, "get_incidents", json!({})).await;
    let payload = read.structured_content.as_ref().unwrap();
    let operation = in1_recovery_plan_operation(&payload["incidents"][0]);

    let prepared = prepare_plan(&client, 0, json!([operation])).await;
    client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();

    // The card's control: send `assumed_from`'s bytes back through the
    // ordinary edit path. No second `Operation` variant is involved.
    let assumed_from = query_document(&core).media_pool[0]
        .assumed_from
        .clone()
        .expect("the auto-apply records what it replaced");
    let revert = json!({
        "op": "set_asset_color_description",
        "asset": 1,
        "color_description": serde_json::to_value(&assumed_from).unwrap(),
    });
    let prepared = prepare_plan(&client, 1, json!([revert])).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(1, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false));

    let asset = query_document(&core).media_pool[0].clone();
    assert_eq!(asset.color_description, in1_untagged_mp4_probe());
    assert_eq!(
        asset.color_description.provenance,
        kinewright_core::ColorProvenance::Inferred,
        "byte-identical means the provenance came back too"
    );
    assert_eq!(asset.assumed_from, None);

    let recorded = invoke_capability(
        &client,
        "resolve_incident",
        json!({"incident_id": id, "expected_revision": 2, "outcome": "reverted"}),
    )
    .await;
    assert_eq!(recorded.is_error, Some(false), "{recorded:?}");
    let payload = recorded.structured_content.as_ref().unwrap();
    assert_eq!(payload["incident"]["state"], "resolved");
    assert_eq!(payload["incident"]["outcome"], "reverted");
    assert_eq!(payload["open_count"], 0);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// IN1 §6.3 rule 16 and §7 rule 8: the server verifies the document against the
/// claimed outcome and refuses by typed code when the two disagree.
#[tokio::test(flavor = "multi_thread")]
async fn in1_a_wrong_outcome_claim_is_refused_by_code() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_fixture, document) = in1_document(&media, In1Source::UntaggedMp4);
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let id = in1_open_incident(&server, 0);

    // Nothing has been applied yet, so `applied` is refused.
    let premature = invoke_capability(
        &client,
        "resolve_incident",
        json!({"incident_id": id, "expected_revision": 0, "outcome": "applied"}),
    )
    .await;
    assert_eq!(premature.is_error, Some(true));
    let details = premature.structured_content.as_ref().unwrap();
    assert_eq!(details["code"], "incident_not_applied");
    assert_eq!(details["field"], "color_description");
    assert_eq!(
        details["allowed"],
        "provenance=agent_assumption with assumed_from present"
    );
    assert!(
        details["recovery_action"]
            .as_str()
            .unwrap()
            .contains("prepare_edit_plan")
    );

    // An unknown id is its own code.
    let missing = invoke_capability(
        &client,
        "resolve_incident",
        json!({"incident_id": 99, "expected_revision": 0, "outcome": "explained"}),
    )
    .await;
    assert_eq!(missing.is_error, Some(true));
    assert_eq!(
        missing.structured_content.as_ref().unwrap()["code"],
        "incident_not_found"
    );

    // Now apply it, then claim the opposite.
    let read = invoke_capability(&client, "get_incidents", json!({})).await;
    let payload = read.structured_content.as_ref().unwrap();
    let operation = in1_recovery_plan_operation(&payload["incidents"][0]);
    let prepared = prepare_plan(&client, 0, json!([operation])).await;
    client
        .call_tool(commit_request(0, &prepared))
        .await
        .unwrap();

    let wrong = invoke_capability(
        &client,
        "resolve_incident",
        json!({"incident_id": id, "expected_revision": 1, "outcome": "reverted"}),
    )
    .await;
    assert_eq!(wrong.is_error, Some(true));
    assert_eq!(
        wrong.structured_content.as_ref().unwrap()["code"],
        "incident_not_reverted"
    );

    // And nothing changed: the incident is still open and still auto_apply.
    let read = invoke_capability(&client, "get_incidents", json!({})).await;
    let payload = read.structured_content.as_ref().unwrap();
    assert_eq!(payload["open_count"], 1);
    assert_eq!(payload["incidents"][0]["state"], "open");
    assert_eq!(payload["incidents"][0]["telemetry"]["tool_calls"], 0);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// IN1 §6.1 rule 3 and §7 rule 9: neither capability is callable as a tool.
#[tokio::test(flavor = "multi_thread")]
async fn in1_neither_capability_is_callable_as_a_tool() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_fixture, document) = in1_document(&media, In1Source::UntaggedMp4);
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    for (name, arguments) in [
        ("get_incidents", json!({})),
        (
            "resolve_incident",
            json!({"incident_id": 1, "expected_revision": 0, "outcome": "explained"}),
        ),
    ] {
        let direct = client
            .call_tool(
                CallToolRequestParams::new(name)
                    .with_arguments(arguments.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(direct.is_error, Some(true), "{name}");
        let text = &direct.content[0].as_text().unwrap().text;
        assert!(
            text.contains("is an internal capability, not an MCP tool"),
            "{name}: {text}"
        );
        assert!(text.contains("invoke_capability"), "{name}: {text}");
    }

    client.cancel().await.unwrap();
    server.shutdown();
}

/// IN1 §6.6 and §9 clause 13, `IN1b` §6.4 rules 7–8 and §9 clause 17, and IN2
/// §6.4 rules 12–13 and §9 clause 19: **three** registry-only capabilities, no
/// served tool, for the **twenty-third** consecutive measurement.
///
/// The registry sextuple is `155 / 64 / 91 / 2 006 996 / 1 851 598 / 129 943`,
/// pinned byte for byte with its decomposition in
/// `server::tests::served_surface_is_small_and_keeps_the_internal_registry_discoverable`;
/// this test pins all six registry numbers and the served quad over the live
/// endpoint.
///
/// **Pin site 3 of 3, and the site that carries the counter** (`IN1b` §6.4
/// rule 7). IN1 §6.6 rule 25 and §9 clause 13 say "both pin sites"; there are
/// three, and erratum `IN1b`-R3 corrects them. The quad does not move because
/// IN2 adds no served tool — `propose_fix` is registry-only and
/// `served_tools()` filters by `COMPACT_TOOL_NAMES`, the same argument IN1 §6.6
/// and `IN1b` §6.4 made for `get_incidents` and `resolve_incident`.
///
/// Renamed from `in1b_the_served_quad_does_not_move_for_the_seventeenth_measurement`
/// to IN2 §9.1 item 33's name; every IN1 and `IN1b` assertion in it is
/// unchanged except the two registry counts and the ceiling. MO2 R25 renames
/// it again from `mo1_…_twenty_first_measurement`: Part A's four generated
/// mutators are registry-only; and MO2 Part B from `…_twenty_second_…`:
/// `preview_solo` is registry-only too.
#[tokio::test(flavor = "multi_thread")]
async fn mo2_the_served_quad_does_not_move_for_the_twenty_third_measurement() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_fixture, document) = in1_document(&media, In1Source::UntaggedMp4);
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    // The served surface does not move: both capabilities are registry-only.
    let tools = client.list_tools(None).await.unwrap().tools;
    assert_eq!(tools.len(), 7, "IN2 adds no served tool");
    assert_eq!(
        tools
            .iter()
            .map(|tool| tool.name.as_ref())
            .collect::<Vec<_>>(),
        kinewright_agent::compact_tool_names()
    );
    for name in [
        "get_incidents",
        "resolve_incident",
        "propose_fix",
        "plan_motion",
        "set_clip_blend_mode",
        "add_adjustment_clip",
        "add_solid_clip",
        "set_solid_color",
        "preview_solo",
        "get_composite_shot",
        "plan_graphic_copy",
        "make_composite",
        "in_composite",
    ] {
        assert!(
            !tools.iter().any(|tool| tool.name == name),
            "{name} must not be served"
        );
    }

    let registry = kinewright_agent::capability_tool_names().unwrap();
    let operations = kinewright_agent::operation_tools().unwrap();
    assert_eq!(
        registry.len(),
        198,
        "IN1 adds two capabilities, IN2 Part A adds propose_fix, MO1 A4a/b/c add six mutators, MO1 Part C adds plan_motion, MO2 Part A adds four mutators, MO2 Part B adds preview_solo; IX1 adds two inspectors; \
         MO3 generates seven composite shot operations and adds get_composite_shot, followed by get_review_range, track_graphic and motion_track; \
         MO6 adds set_title_reveal_curve, set_title_animation, plan_graphic_copy, set_template_fields, list_graphics and plan_graphic; \
         angle switching adds plan_angle_cuts; MO5 adds set_clip_track_matte; pasting adds plan_paste_clips; the project format adds set_project_format; JA-4 adds get_script_takes; layer parenting adds set_clip_parent; exporting with transparency adds queue_transparent_export; shapes add add_shape_clip and set_shape_kind; MO4 adds set_clip_time_remap, trim_remapped_clip and plan_speed_ramp; MO9 adds add_particle_clip. BL1 adds import_model, get_model_parts, get_model_cameras, plan_camera_match, add_model_clip, set_model_screen, set_model_camera, inspect_blender_scene, render_blender_still and render_blender_clip. Project decisions add get_project_decisions"
    );
    assert_eq!(
        operations.len(),
        85,
        "MO2 Part A adds four Operation variants, MO3 seven, MO6 three, MO5 one, the project format one, layer parenting one, shapes two, MO4 two, MO9 one and BL1 three"
    );
    assert_eq!(registry.len() - operations.len(), 113);
    // MO2 R25/R30 (review 1 S1): the registry byte trio beside the counts.
    let registry_metrics = kinewright_agent::capability_tool_metrics().unwrap();
    assert_eq!(
        (
            registry_metrics.tool_count,
            registry_metrics.serialized_bytes,
            registry_metrics.input_schema_bytes,
            registry_metrics.description_bytes
        ),
        (198, 632_453, 434_151, 165_669),
        "registry={registry_metrics:?}"
    );
    let state = registry
        .iter()
        .position(|entry| entry == "get_timeline_state")
        .unwrap();
    assert_eq!(
        registry.get(state + 1).map(String::as_str),
        Some("get_incidents"),
        "IN1 §6.1: get_incidents is registered directly after get_timeline_state"
    );
    assert_eq!(
        registry.get(state + 2).map(String::as_str),
        Some("resolve_incident")
    );
    assert_eq!(
        registry.get(state + 3).map(String::as_str),
        Some("propose_fix"),
        "IN2 §4.1 rule 2: propose_fix is registered directly after resolve_incident"
    );

    let metrics = server.tool_surface_metrics();
    assert_eq!(
        (
            metrics.tool_count,
            metrics.serialized_bytes,
            metrics.input_schema_bytes,
            metrics.description_bytes
        ),
        (7, 5_660, 3_510, 998),
        "the served quad does not move for the twenty-third consecutive measurement: {metrics:?}"
    );

    // IN1 §6.2 rule 9, `IN1b` §3.11 rule 43 and IN2 §4.2 rule 11: the two
    // token budgets are real constants, not adjectives. 819 does not move —
    // every field IN2 adds carries a `skip_serializing_if` — and the ceiling
    // moves to the smallest power of two above the worst of the 18 944 shapes
    // `server::tests::in2b_the_ceiling_holds_with_names_saturated_and_819_unmoved` measures.
    assert_eq!(kinewright_agent::IN1_INCIDENT_SERIALIZED_BYTES, 819);
    assert_eq!(
        kinewright_agent::IN1_INCIDENT_SERIALIZED_CEILING_BYTES,
        4_096
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// IN2 §9 clause 17 and §9.1 item 21, from **outside** the crate: the scripted
/// driver and the session pump are ordinary public surface.
///
/// The property clause 17 needs is that `ScriptedDriver` is reachable from a
/// test that is not inside `kinewright-agent` — which is the whole reason it is
/// production code rather than `eval.rs`'s `#[cfg(test)]` fake. The
/// application's own tests take this crate with `default-features = false` and
/// reach exactly this surface.
#[tokio::test(flavor = "multi_thread")]
async fn in2_the_scripted_driver_and_the_pump_are_public_surface() {
    use std::sync::atomic::AtomicBool;

    use kinewright_agent::{
        ConfirmationPolicy, ScriptedCall, ScriptedDriver, ScriptedTurn, SessionLimits, SessionStop,
        SharedCounters, pump_session,
    };
    use kinewright_core::{AgentDriver, SessionConfig};

    let core = Core::for_test(Document::default()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core, media.clone(), media).unwrap();

    let call = |tool: &str| ScriptedCall {
        tool: tool.to_owned(),
        arguments: json!({}),
    };
    let driver = ScriptedDriver::new(vec![
        ScriptedTurn::new(vec![call("get_timeline_state")], "read the cut"),
        ScriptedTurn::new(vec![call("get_timeline_state")], "read it again"),
    ]);
    let endpoint = server.endpoint().to_owned();
    let (stop, counters) = tokio::task::spawn_blocking(move || {
        let mut session = driver
            .start_session(SessionConfig {
                mcp_url: Some(endpoint),
                tool_names: Some(
                    kinewright_agent::INVESTIGATOR_TOOL_NAMES
                        .iter()
                        .map(|name| (*name).to_owned())
                        .collect(),
                ),
                ..SessionConfig::default()
            })
            .expect("the scripted session starts");
        let events = session.events();
        let mut prompts = ["first".to_owned(), "second".to_owned()].into_iter();
        let shared = Arc::new(SharedCounters::default());
        let cancel = Arc::new(AtomicBool::new(false));
        let mut observer = kinewright_agent::QuietObserver;
        pump_session(
            session.as_mut(),
            &events,
            &mut prompts,
            None,
            ConfirmationPolicy::RejectAndStop,
            &SessionLimits {
                max_turns: 6,
                max_wall_time: Duration::from_secs(30),
                max_tokens: None,
            },
            &shared,
            &cancel,
            &mut observer,
        )
    })
    .await
    .unwrap();

    assert_eq!(stop, SessionStop::Completed);
    assert_eq!(counters.turns, 2, "{counters:?}");
    assert_eq!(counters.tool_calls, 2, "two real calls, one per turn");
    assert_eq!(kinewright_agent::INVESTIGATOR_TOOL_NAMES.len(), 6);
    server.shutdown();
}

/// Item 34 (`IN2B` §9 rule 4): `get_incidents` serves the stored
/// `subject_name`, and omits the key when the incident carries none — no
/// schema change, the derive's `skip_serializing_if` does it.
/// Handler-level and headless: two incidents observed straight into the
/// server's log, read back through the real `invoke_capability` round trip.
#[tokio::test(flavor = "multi_thread")]
async fn in2b_get_incidents_returns_the_observed_name() {
    let core = Core::for_test(Document::default()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    {
        let handle = server.incident_log_handle();
        let mut log = handle.write().unwrap();
        let mut named = kinewright_core::IncidentObservation::plain(
            kinewright_core::IncidentCode::Label(kinewright_core::LabelIncident::Look),
            kinewright_core::IncidentSubject::Project,
            "named sighting",
            kinewright_core::TimelineRevision(0),
        );
        named.name = Some("Interview A".to_owned());
        assert!(
            matches!(log.observe(named), kinewright_core::Observed::Opened(_)),
            "the named observation opens"
        );
        let unnamed = kinewright_core::IncidentObservation::plain(
            kinewright_core::IncidentCode::Label(kinewright_core::LabelIncident::Look),
            kinewright_core::IncidentSubject::Project,
            "plain sighting",
            kinewright_core::TimelineRevision(0),
        );
        assert!(
            matches!(log.observe(unnamed), kinewright_core::Observed::Opened(_)),
            "the unnamed observation opens beside it"
        );
    }

    let read = invoke_capability(&client, "get_incidents", json!({})).await;
    assert_eq!(read.is_error, Some(false));
    let payload = read.structured_content.as_ref().unwrap();
    let incidents = payload["incidents"].as_array().unwrap();
    assert_eq!(incidents.len(), 2, "{payload}");
    let named = incidents
        .iter()
        .find(|incident| incident["observed"] == "named sighting")
        .expect("the named incident serves");
    assert_eq!(named["subject_name"], "Interview A");
    let unnamed = incidents
        .iter()
        .find(|incident| incident["observed"] == "plain sighting")
        .expect("the unnamed incident serves");
    assert!(
        unnamed.get("subject_name").is_none(),
        "no schema change: the key is absent, not null"
    );
    server.shutdown();
}

// ------------------------------------------------------------ MO2 R24/R25

fn mo2_solo_clip(id: u64, content: kinewright_core::ClipContent, span: i64) -> Clip {
    Clip {
        enabled: true,
        enabled_curve: None,
        id: ClipId(id),
        asset: AssetId::default(),
        source_range: TimeCode::ZERO..TimeCode(span),
        content,
        timeline_start: TimeCode::ZERO,
        effects: Vec::new(),
        transition_in: None,
        link: None,
        picture_only: false,
        audio_gain_tenth_db: 0,
        audio_fade_in_frames: TimeCode::ZERO,
        audio_fade_out_frames: TimeCode::ZERO,
        speed_percent: 100,
        audio_gain_curve: None,
        blend_mode: kinewright_core::BlendMode::Normal,
        track_matte: None,
        parent: None,
        time_remap: None,
    }
}

fn mo2_solo_solid(id: u64, [r, g, b]: [u8; 3], span: i64) -> Clip {
    let color = kinewright_core::SolidColor { r, g, b };
    mo2_solo_clip(id, kinewright_core::ClipContent::Solid(color), span)
}

/// An adjustment lifting exposure by two stops over its below-stack.
fn mo2_solo_adjustment(id: u64, span: i64) -> Clip {
    let mut clip = mo2_solo_clip(id, kinewright_core::ClipContent::Adjustment, span);
    clip.effects.push(Effect {
        id: EffectId(id),
        name: "primary_correction".to_owned(),
        parameters: [(
            "exposure_milli_stops".to_owned(),
            ParamValue::Integer(2_000),
        )]
        .into(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    });
    clip
}

/// Push `clips` as new video tracks above whatever `document` holds.
fn mo2_solo_stack(mut document: Document, clips: Vec<Clip>) -> Document {
    for clip in clips {
        let id = TrackId(document.tracks.len() as u64 + 1);
        document.tracks.push(Track {
            id,
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![clip],
        });
    }
    document.validate().unwrap();
    document
}

async fn mo2_solo_start(document: Document) -> (McpServer, RunningService<RoleClient, ()>) {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(Core::for_test(document).unwrap(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    (server, client)
}

/// One strip decoded from the response's `ContentBlock::image`.
fn mo2_solo_png(result: &CallToolResult) -> image::RgbaImage {
    let png = result.content[1]
        .as_image()
        .expect("the strip image")
        .data
        .clone();
    image::load_from_memory(&BASE64.decode(png).unwrap())
        .unwrap()
        .to_rgba8()
}

/// The strip PNG, report and serialized response all inside R25, measured
/// on what crossed the endpoint.
fn mo2_assert_solo_budgets(result: &CallToolResult) {
    let report = result.structured_content.as_ref().unwrap();
    let png = BASE64
        .decode(&result.content[1].as_image().unwrap().data)
        .unwrap();
    assert!(png.len() <= 768 * 1024, "png {} B", png.len());
    assert_eq!(report["png_bytes"], png.len());
    assert!(report.to_string().len() <= 4 * 1024, "{report}");
    let wire = serde_json::to_vec(result).unwrap().len();
    assert!(wire <= 1_056 * 1024, "response {wire} B");
}

/// §13 gate 8: soloing an adjustment returns BEFORE-over-AFTER pairs over
/// its true below-stack, with the layer above hidden, and the report names
/// provenance, counts, hashes and inactive cells.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn adjustment_solo_returns_pair() {
    let red = [160, 40, 40];
    let document = mo2_solo_stack(
        Document {
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![
            mo2_solo_solid(1, red, 12),
            mo2_solo_adjustment(2, 12),
            mo2_solo_solid(3, [20, 220, 20], 12),
        ],
    );
    let mut hidden = document.clone();
    hidden.tracks[2].clips[0].enabled = false;
    let (server, client) = mo2_solo_start(document).await;

    let solo = |clip: u64, extra: serde_json::Value| {
        let mut arguments = json!({"expected_revision": 0, "clip_id": clip});
        arguments
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        invoke_capability(&client, "preview_solo", arguments)
    };

    // The pair, even when `isolated` is asked for: an adjustment is always `below`.
    let result = solo(2, json!({"samples": 16, "context": "isolated"})).await;
    assert_eq!(result.is_error, Some(false), "{result:?}");
    mo2_assert_solo_budgets(&result);
    let report = result.structured_content.clone().unwrap();
    assert_eq!(report["pairs"], true);
    assert_eq!(report["context"], "below");
    assert_eq!(report["layout"], "before_row_over_after_row");
    assert_eq!(
        (report["requested"].clone(), report["emitted"].clone()),
        (json!(16), json!(8))
    );
    assert_eq!(report["degraded"], serde_json::Value::Null);
    assert_eq!(report["cell"], json!({"width": 160, "height": 90}));
    assert_eq!(report["provenance"]["full_resolution"], true);
    assert!(!report["provenance"]["backend"].as_str().unwrap().is_empty());
    let frames: Vec<i64> = report["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|sample| {
            let hashes = sample["hashes"].as_array().unwrap();
            assert_eq!(hashes.len(), 2, "{sample}");
            assert_ne!(hashes[0], hashes[1], "the adjustment changes the frame");
            sample["frame"].as_i64().unwrap()
        })
        .collect();
    assert_eq!(frames, [0, 1, 3, 4, 6, 7, 9, 11], "floor(i×11/7)");
    let strip = mo2_solo_png(&result);
    assert_eq!(strip.dimensions(), (8 * 160, 2 * 90));
    let before = strip.get_pixel(80, 45).0;
    let after = strip.get_pixel(80, 90 + 45).0;
    assert!(
        before[0] > before[1] + 60,
        "BEFORE is the red below-stack: {before:?}"
    );
    assert!(
        after[0] > before[0] + 30,
        "AFTER is lifted two stops: {after:?} vs {before:?}"
    );
    assert!(
        strip.pixels().all(|pixel| pixel.0[1] <= pixel.0[0]),
        "the green solid above the adjustment is hidden"
    );

    // Full resolution: one midpoint floor((12−1)/2) = 5, still a pair.
    let full = solo(2, json!({"full_res": true})).await;
    assert_eq!(full.is_error, Some(false), "{full:?}");
    let report = full.structured_content.clone().unwrap();
    assert_eq!(report["samples"][0]["frame"], 5);
    assert_eq!(
        (report["requested"].clone(), report["emitted"].clone()),
        (json!(1), json!(1))
    );
    assert_eq!(mo2_solo_png(&full).dimensions(), (160, 180));

    // A `normal` solid defaults to isolated; k = min(16, L) samples with no duplicates.
    let single = solo(1, json!({"samples": 16})).await;
    let report = single.structured_content.clone().unwrap();
    assert_eq!(
        (report["context"].clone(), report["pairs"].clone()),
        (json!("isolated"), json!(false))
    );
    assert_eq!(report["emitted"], 12);
    let frames: Vec<_> = report["samples"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["frame"].as_i64().unwrap())
        .collect();
    assert_eq!(frames, (0..12).collect::<Vec<_>>());

    // Typed refusals: a missing clip, a sample count outside 2..16, a stale revision.
    let missing = solo(99, json!({})).await;
    assert_eq!(missing.is_error, Some(true));
    assert_eq!(
        missing.structured_content.unwrap()["code"],
        "solo_clip_not_visible"
    );
    let invalid = solo(1, json!({"samples": 1})).await;
    assert_eq!(
        invalid.structured_content.unwrap()["code"],
        "solo_invalid_samples"
    );
    let stale = invoke_capability(
        &client,
        "preview_solo",
        json!({"expected_revision": 7, "clip_id": 1}),
    )
    .await;
    assert_eq!(stale.is_error, Some(true));
    assert!(
        stale.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("revision conflict")
    );
    client.cancel().await.unwrap();
    server.shutdown();

    // A disabled clip yields inactive cells with a reason, never a silent gap.
    let (server, client) = mo2_solo_start(hidden).await;
    let result = invoke_capability(
        &client,
        "preview_solo",
        json!({"expected_revision": 0, "clip_id": 3, "samples": 2}),
    )
    .await;
    assert_eq!(result.is_error, Some(false), "{result:?}");
    let report = result.structured_content.clone().unwrap();
    for sample in report["samples"].as_array().unwrap() {
        assert_eq!(
            (sample["active"].clone(), sample["reason"].clone()),
            (json!(false), json!("clip_disabled"))
        );
    }
    assert_eq!(mo2_solo_png(&result).dimensions(), (2 * 160, 90));
    client.cancel().await.unwrap();
    server.shutdown();
}

/// Uniform per-pixel noise, lossless managed BT.709, so the strip PNG cannot
/// compress away.
fn mo2_noise_media(width: u32, height: u32) -> GeneratedMedia {
    let source = format!(
        "nullsrc=s={width}x{height}:r=30,geq=lum='random(1)*255':cb='random(2)*255':cr='random(3)*255'"
    );
    let mut arguments = vec!["-f", "lavfi", "-i", &source, "-frames:v", "12", "-qp", "0"];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    GeneratedMedia::ffmpeg("mo2-solo-noise", &arguments, "mp4")
}

/// §13 gate 9: every strip stays inside R25 on the wire; noise that cannot
/// fit degrades samples, then (for pairs) bounds, and full resolution
/// that cannot fit refuses JSON-only.
#[tokio::test(flavor = "multi_thread")]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(clippy::too_many_lines)]
async fn solo_strip_inside_byte_budget() {
    let probe = FfmpegMediaEngine::legacy_fixture().unwrap();
    for (width, height) in [(1280_u32, 720_u32), (720, 1280)] {
        let media = mo2_noise_media(width, height);
        let asset = probe.probe(media.path()).unwrap();
        let portrait = height > width;
        let base = single_clip_document(asset);
        let span = base.duration.0;
        let document = if portrait {
            mo2_solo_stack(base, vec![mo2_solo_adjustment(2, span)])
        } else {
            base
        };
        let target = if portrait { 2 } else { 1 };
        let (server, client) = mo2_solo_start(document).await;
        let result = invoke_capability(
            &client,
            "preview_solo",
            json!({"expected_revision": 0, "clip_id": target, "samples": 16}),
        )
        .await;
        assert_eq!(result.is_error, Some(false), "{width}x{height}: {result:?}");
        mo2_assert_solo_budgets(&result);
        let report = result.structured_content.clone().unwrap();
        assert_eq!(report["emitted"], 2, "{report}");
        let frames: Vec<_> = report["samples"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["frame"].as_i64().unwrap())
            .collect();
        assert_eq!(frames, [0, span - 1]);
        if portrait {
            assert_eq!(report["degraded"], "samples_then_bounds", "{report}");
            assert_eq!(report["cell"], json!({"width": 160, "height": 284}));
            assert_eq!(
                report["samples"][1]["hashes"].as_array().unwrap().len(),
                2,
                "pairs stay together"
            );
        } else {
            assert_eq!(report["degraded"], "samples", "{report}");
            assert_eq!(report["cell"], json!({"width": 320, "height": 180}));
        }

        // Full resolution is never downsampled: noise past 768 KiB refuses, JSON-only.
        let full = invoke_capability(
            &client,
            "preview_solo",
            json!({"expected_revision": 0, "clip_id": target, "full_res": true}),
        )
        .await;
        assert_eq!(full.is_error, Some(true), "{full:?}");
        assert!(full.content.iter().all(|block| block.as_image().is_none()));
        let body = full.structured_content.unwrap();
        assert_eq!(
            (body["code"].clone(), body["applied"].clone()),
            (json!("solo_over_budget"), json!(false))
        );
        client.cancel().await.unwrap();
        server.shutdown();
    }

    // Flat solids fit at 16 samples with no degradation.
    let document = mo2_solo_stack(
        Document {
            fps: Rational::new(30, 1).unwrap(),
            resolution: (1920, 1080),
            duration: TimeCode(40),
            ..Document::default()
        },
        vec![mo2_solo_solid(1, [30, 60, 90], 40)],
    );
    let (server, client) = mo2_solo_start(document).await;
    let result = invoke_capability(
        &client,
        "preview_solo",
        json!({"expected_revision": 0, "clip_id": 1, "samples": 16}),
    )
    .await;
    mo2_assert_solo_budgets(&result);
    let report = result.structured_content.clone().unwrap();
    assert_eq!(
        (report["emitted"].clone(), report["degraded"].clone()),
        (json!(16), serde_json::Value::Null)
    );
    assert_eq!(mo2_solo_png(&result).dimensions(), (16 * 320, 180));
    client.cancel().await.unwrap();
    server.shutdown();
}

/// MO2 R28: solo's peak compositor resources and elapsed time, reported (its
/// budgets are gate 9's). A 1080p clip under an adjustment, the adjustment
/// soloed at 16 samples and at full resolution, on the fallback adapter.
#[test]
#[cfg_attr(
    not(feature = "slow-tests"),
    ignore = "slow tier: cargo test --features slow-tests"
)]
#[allow(clippy::cast_precision_loss)]
fn r28_solo_peak_resources_and_elapsed() {
    use kinewright_agent::{SoloArgs, preview_solo};
    let gpu = kinewright_media::GpuContext::headless(true).unwrap();
    let data = kinewright_media::test_support::TempDirectory::new("mo2-r28-solo");
    let engine = FfmpegMediaEngine::new_with_gpu_and_data_dir(gpu.clone(), data.path("data"))
        .unwrap()
        .into_legacy_fixture();
    let source = "testsrc2=size=1920x1080:rate=30";
    let mut arguments = vec!["-f", "lavfi", "-i", source, "-frames:v", "60"];
    arguments.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    let media = GeneratedMedia::ffmpeg("mo2-r28-solo", &arguments, "mp4");
    let base = single_clip_document(engine.probe(media.path()).unwrap());
    let span = base.duration.0;
    let document = mo2_solo_stack(base, vec![mo2_solo_adjustment(2, span)]);
    let mut final_modes = Vec::new();
    for full_res in [false, true] {
        let args = SoloArgs {
            expected_revision: kinewright_core::TimelineRevision(0),
            clip_id: ClipId(2),
            samples: 16,
            context: None,
            full_res,
        };
        let started = std::time::Instant::now();
        let strip = preview_solo(&engine, args.expected_revision, &document, &args);
        let elapsed = started.elapsed();
        let peak = gpu.ledger().peak_bytes();
        final_modes.push(full_res);
        let verified = strip.as_ref().expect("R28 must measure a rendered strip");
        assert_eq!(verified.report["pairs"], true);
        assert_eq!(verified.report["requested"], if full_res { 1 } else { 16 });
        assert_eq!(verified.report["emitted"], if full_res { 1 } else { 8 });
        assert!(peak > 0);

        println!(
            "R28 solo full_res={full_res} ok={} elapsed_ms={} ledger_peak_mib={:.1} live_mib={:.1}",
            strip.is_ok(),
            elapsed.as_millis(),
            peak as f64 / f64::from(1 << 20),
            gpu.ledger().live_bytes() as f64 / f64::from(1 << 20)
        );
        assert!(peak <= 384 << 20, "solo at 1080p holds the R28 ceiling");
    }
    assert_eq!(final_modes, [false, true], "both R28 modes measured");
}

/// MO2 B2 fix round 1: review 1's controlled probes, kept as regressions.
///
/// A proof double stands in for the renderer so the arithmetic, temporal and
/// boundary contract is exact and cheap: every call records the frame and the
/// enabled clips it saw, and its pixels encode both. The real-endpoint gates
/// above stay the renderer's evidence; these pin what they cannot reach.
mod mo2_solo_review {
    use std::sync::Mutex;

    use kinewright_agent::{SoloArgs, SoloContext, SoloError, SoloStrip, preview_solo};
    use kinewright_core::{
        BlendMode, MonitorProof, MonitorProofMetadata, RgbaImage, SceneStatus, SilenceStatus,
        TimelineRevision, TimelineSceneChange, TimelineSilenceSpan, TimelineTranscriptWord,
        TranscriptStatus, VisualAssetResult,
    };

    use super::*;

    /// Records `(frame, enabled clip ids)` per proof; pixels are
    /// `[frame, Σ ids, 91]`, or xorshift noise when `noise`; a nonzero
    /// `panic_len` makes proofs and probes panic with that many payload
    /// bytes instead.
    #[derive(Default)]
    struct ProofDouble {
        calls: Mutex<Vec<(i64, Vec<u64>)>>,
        noise: bool,
        adapter_len: usize,
        panic_len: usize,
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    impl Analysis for ProofDouble {
        fn request_waveform(&self, _: MediaAsset, _: u64) -> bool {
            false
        }
        fn request_thumbnail(&self, _: MediaAsset, _: TimeCode, _: u32, _: u64) -> bool {
            false
        }
        fn visual_asset_results(&self) -> crossbeam_channel::Receiver<VisualAssetResult> {
            crossbeam_channel::unbounded().1
        }
        fn probe(&self, _: &std::path::Path) -> Result<MediaAsset, MediaError> {
            assert!(self.panic_len == 0, "{}", "p".repeat(self.panic_len));
            Err(MediaError::NotImplemented)
        }
        fn thumbnail_at(&self, _: TimeCode, _: u32) -> Result<RgbaImage, MediaError> {
            Err(MediaError::NotImplemented)
        }
        fn request_transcription(&self, _: MediaAsset) {}
        fn transcript_status(&self, _: &MediaAsset) -> TranscriptStatus {
            TranscriptStatus::NotRequested
        }
        fn timeline_transcript(
            &self,
            _: &Document,
            _: Option<std::ops::Range<TimeCode>>,
        ) -> Result<Vec<TimelineTranscriptWord>, MediaError> {
            Ok(vec![])
        }
        fn request_silence_detection(&self, _: MediaAsset) {}
        fn silence_status(&self, _: &MediaAsset) -> SilenceStatus {
            SilenceStatus::NotRequested
        }
        fn timeline_silences(
            &self,
            _: &Document,
            _: Option<std::ops::Range<TimeCode>>,
            _: TimeCode,
        ) -> Result<Vec<TimelineSilenceSpan>, MediaError> {
            Ok(vec![])
        }
        fn request_scene_detection(&self, _: MediaAsset) {}
        fn scene_status(&self, _: &MediaAsset) -> SceneStatus {
            SceneStatus::NotRequested
        }
        fn timeline_scene_changes(
            &self,
            _: &Document,
            _: Option<std::ops::Range<TimeCode>>,
            _: u16,
        ) -> Result<Vec<TimelineSceneChange>, MediaError> {
            Ok(vec![])
        }
        fn monitor_proof_for_document(
            &self,
            doc: Arc<Document>,
            at: TimeCode,
        ) -> Result<MonitorProof, MediaError> {
            assert!(self.panic_len == 0, "{}", "p".repeat(self.panic_len));
            let active: Vec<_> = (doc.tracks.iter().flat_map(|t| &t.clips))
                .filter(|c| c.is_enabled_at(TimeCode(at.0 - c.timeline_start.0)))
                .map(|c| c.id.0)
                .collect();
            self.calls.lock().unwrap().push((at.0, active.clone()));
            let (width, height) = doc.resolution;
            assert!(
                width <= 8192 && height <= 8192,
                "proof must be refused before an unsafe raster allocation"
            );
            let count = width as usize * height as usize;
            let sum = active.iter().sum::<u64>();
            let mut pixels = Vec::with_capacity(count * 4);
            let mut state = (at.0 as u64).wrapping_add(0x00ab_c123).wrapping_add(sum);
            for _ in 0..count {
                if self.noise {
                    for _ in 0..3 {
                        state ^= state << 13;
                        state ^= state >> 7;
                        state ^= state << 17;
                        pixels.push(state as u8);
                    }
                } else {
                    pixels.extend_from_slice(&[at.0 as u8, sum as u8, 91]);
                }
                pixels.push(255);
            }
            let mut metadata = MonitorProofMetadata::test_double();
            if self.adapter_len > 0 {
                metadata.adapter = "a".repeat(self.adapter_len);
            }
            Ok(MonitorProof {
                image: RgbaImage {
                    width,
                    height,
                    pixels,
                },
                metadata,
            })
        }
    }

    /// A solid (clip 1), and over it an adjustment (clip 2) when `paired`.
    fn doc(width: u32, height: u32, length: i64, paired: bool) -> Document {
        let mut clips = vec![mo2_solo_solid(1, [40, 70, 90], length)];
        if paired {
            clips.push(mo2_solo_adjustment(2, length));
        }
        let base = Document {
            resolution: (width, height),
            duration: TimeCode(length),
            ..Document::default()
        };
        mo2_solo_stack(base, clips)
    }

    fn args(paired: bool) -> SoloArgs {
        SoloArgs {
            expected_revision: TimelineRevision(0),
            clip_id: ClipId(if paired { 2 } else { 1 }),
            samples: 16,
            context: None,
            full_res: false,
        }
    }

    fn solo(
        document: &Document,
        args: &SoloArgs,
        proof: &dyn Analysis,
    ) -> Result<SoloStrip, SoloError> {
        preview_solo(proof, TimelineRevision(0), document, args)
    }

    fn frames(strip: &SoloStrip) -> Vec<i64> {
        (strip.report["samples"].as_array().unwrap().iter())
            .map(|sample| sample["frame"].as_i64().unwrap())
            .collect()
    }

    /// A valid `i64::MAX`-frame span samples in wide arithmetic, not a panic.
    #[test]
    #[allow(clippy::cast_possible_truncation)]
    fn huge_frame_span_is_safe() {
        let mut document = doc(8, 8, i64::MAX, false);
        document.tracks[0].clips[0].enabled = false;
        document.validate().unwrap();
        let proof = ProofDouble::default();
        let outcome = std::panic::catch_unwind(|| solo(&document, &args(false), &proof));
        let strip = outcome.expect("a valid i64 span must not panic").unwrap();
        let expected: Vec<_> = (0..16_i128)
            .map(|i| (i * (i128::from(i64::MAX) - 1) / 15) as i64)
            .collect();
        assert_eq!(frames(&strip), expected);
    }

    /// A `u32::MAX` square pair is refused typed before any multiplication
    /// can overflow, and before a single proof.
    #[test]
    fn oversized_pair_refuses_before_multiplication() {
        let document = doc(u32::MAX, u32::MAX, 1, true);
        let proof = ProofDouble::default();
        for full_res in [true, false] {
            let args = SoloArgs {
                full_res,
                ..args(true)
            };
            let outcome = std::panic::catch_unwind(|| solo(&document, &args, &proof));
            let outcome = outcome.expect("an oversized raster must refuse, not panic");
            assert!(
                matches!(outcome, Err(SoloError::SoloOverBudget { .. })),
                "{outcome:?}"
            );
        }
        assert!(proof.calls.lock().unwrap().is_empty());
    }

    /// The 8192 side and 16 Mpx decoded limits hold at their exact edges; a
    /// one-frame span emits exactly one sample.
    #[test]
    fn dimension_limits_and_single_frame() {
        let proof = ProofDouble::default();
        let full = SoloArgs {
            full_res: true,
            ..args(true)
        };
        for (width, height) in [(8193, 1), (4096, 4096), (8192, 2049)] {
            let outcome = solo(&doc(width, height, 1, true), &full, &proof);
            assert!(
                matches!(outcome, Err(SoloError::SoloOverBudget { .. })),
                "{width}x{height}: {outcome:?}"
            );
        }
        assert!(proof.calls.lock().unwrap().is_empty());
        let edge = SoloArgs {
            full_res: true,
            ..args(false)
        };
        let strip = solo(&doc(8192, 1, 1, false), &edge, &proof).unwrap();
        assert_eq!(strip.image.width, 8192);
        let strip = solo(&doc(4096, 2048, 1, true), &full, &proof).unwrap();
        assert_eq!((strip.image.width, strip.image.height), (4096, 4096));
        for paired in [false, true] {
            let strip = solo(&doc(17, 35, 1, paired), &args(paired), &proof).unwrap();
            assert_eq!(strip.report["emitted"], 1);
            assert_eq!(frames(&strip), [0]);
            mo2_assert_solo_budgets(&strip.to_result());
        }
    }

    /// An empty source span refuses typed; a shifted span samples its own
    /// project frames.
    #[test]
    fn empty_and_outside_span() {
        let proof = ProofDouble::default();
        let mut document = doc(8, 8, 1, false);
        document.tracks[0].clips[0].source_range.end = TimeCode(0);
        let outcome = solo(&document, &args(false), &proof);
        assert!(
            matches!(outcome, Err(SoloError::SoloWindowEmpty { .. })),
            "{outcome:?}"
        );
        let mut document = doc(8, 8, 5, false);
        document.tracks[0].clips[0].timeline_start = TimeCode(10);
        document.duration = TimeCode(15);
        document.validate().unwrap();
        let strip = solo(&document, &args(false), &proof).unwrap();
        assert_eq!(frames(&strip), [10, 11, 12, 13, 14]);
    }

    /// Each sample renders at its own project frame, BEFORE then AFTER, over
    /// the true below-stack with keyed upper layers hidden; the clip's local
    /// enable curve yields inactive cells; blend picks the default context.
    #[test]
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn exact_context_pairs_and_local_enable() {
        let mut document = doc(17, 31, 12, true);
        document.tracks.push(Track {
            id: TrackId(3),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![mo2_solo_solid(3, [0, 255, 0], 12)],
        });
        for track in &mut document.tracks {
            track.clips[0].timeline_start = TimeCode(20);
        }
        document.duration = TimeCode(32);
        let hold = |keys: serde_json::Value| Some(serde_json::from_value(keys).unwrap());
        document.tracks[2].clips[0].enabled_curve =
            hold(json!({"keyframes": [{"at": 0, "value": 1, "interpolation": "hold"}]}));
        document.tracks[1].clips[0].enabled_curve = hold(json!({"keyframes": [
            {"at": 0, "value": 1, "interpolation": "hold"},
            {"at": 5, "value": 0, "interpolation": "hold"}
        ]}));
        document.validate().unwrap();
        let original = document.clone();
        let proof = ProofDouble::default();
        let strip = solo(&document, &args(true), &proof).unwrap();
        let expected = [20, 21, 23, 24, 26, 27, 29, 31];
        assert_eq!(frames(&strip), expected);
        for (column, frame) in expected.into_iter().enumerate() {
            let sample = &strip.report["samples"][column];
            assert_eq!(sample["active"], frame < 25, "{sample}");
            if frame < 25 {
                for (row, ids) in [(0, 1), (1, 3)] {
                    let at = (row * 31 * strip.image.width as usize + column * 17) * 4;
                    assert_eq!(&strip.image.pixels[at..at + 3], &[frame as u8, ids, 91]);
                }
            }
        }
        assert_eq!(
            *proof.calls.lock().unwrap(),
            [20, 21, 23, 24]
                .into_iter()
                .flat_map(|frame| [(frame, vec![1]), (frame, vec![1, 2])])
                .collect::<Vec<_>>()
        );
        assert_eq!(document, original, "the snapshot is never mutated");

        let mut screen = mo2_solo_solid(2, [20, 30, 40], 12);
        (screen.timeline_start, screen.blend_mode) = (TimeCode(20), BlendMode::Screen);
        document.tracks[1].clips[0] = screen;
        let mut pair = SoloArgs {
            samples: 2,
            ..args(true)
        };
        let proof = ProofDouble::default();
        solo(&document, &pair, &proof).unwrap();
        assert_eq!(
            proof.calls.lock().unwrap()[0],
            (20, vec![1, 2]),
            "non-normal: below"
        );
        pair.context = Some(SoloContext::Isolated);
        let proof = ProofDouble::default();
        solo(&document, &pair, &proof).unwrap();
        assert_eq!(
            proof.calls.lock().unwrap()[0],
            (20, vec![2]),
            "explicit isolation"
        );
    }

    /// Incompressible odd sizes either fit every budget after degrading or
    /// refuse typed; oversized report metadata refuses on `report_bytes`.
    #[test]
    fn adversarial_budgets() {
        let mut refusals = 0;
        for (width, height, paired) in [
            (321, 639, false),
            (321, 639, true),
            (641, 1281, true),
            (319, 641, false),
            (1, 8192, true),
        ] {
            let proof = ProofDouble {
                noise: true,
                ..ProofDouble::default()
            };
            let strip = match solo(&doc(width, height, 17, paired), &args(paired), &proof) {
                Ok(strip) => strip,
                Err(SoloError::SoloOverBudget { .. }) => {
                    refusals += 1;
                    continue;
                }
                other => panic!("{other:?}"),
            };
            mo2_assert_solo_budgets(&strip.to_result());
            let emitted = strip.report["emitted"].as_u64().unwrap();
            assert!(emitted == 2 || emitted == if paired { 8 } else { 16 });
            for sample in strip.report["samples"].as_array().unwrap() {
                let hashes = sample["hashes"].as_array().unwrap().len();
                assert_eq!(hashes, if paired { 2 } else { 1 });
            }
        }
        assert_eq!(
            refusals, 1,
            "only the 321×639 noise pair exceeds the PNG cap"
        );
        let proof = ProofDouble {
            noise: true,
            ..ProofDouble::default()
        };
        let full = SoloArgs {
            full_res: true,
            ..args(false)
        };
        let outcome = solo(&doc(641, 481, 17, false), &full, &proof);
        assert!(
            matches!(outcome, Err(SoloError::SoloOverBudget { .. })),
            "{outcome:?}"
        );
        let proof = ProofDouble {
            adapter_len: 5000,
            ..ProofDouble::default()
        };
        let outcome = solo(&doc(8, 8, 17, false), &args(false), &proof);
        assert!(
            matches!(
                outcome,
                Err(SoloError::SoloOverBudget {
                    limit: "report_bytes",
                    ..
                })
            ),
            "{outcome:?}"
        );
    }

    /// Base64 rounding at the PNG cap still leaves envelope headroom.
    #[test]
    fn base64_rounding_and_envelope_headroom() {
        for raw in [786_430, 786_431, 786_432] {
            let strip = SoloStrip {
                image: RgbaImage {
                    width: 1,
                    height: 1,
                    pixels: vec![0; 4],
                },
                png: vec![0; raw],
                report: json!({"padding": "q".repeat(4000)}),
            };
            let result = strip.to_result();
            let encoded = &result.content[1].as_image().unwrap().data;
            assert_eq!(encoded.len(), 4 * raw.div_ceil(3));
            let envelope = json!({"jsonrpc": "2.0", "id": u64::MAX, "result": result});
            assert!(serde_json::to_vec(&envelope).unwrap().len() <= 1_056 * 1024);
        }
    }

    /// An 8193-px thumbnail request refuses typed before the renderer's
    /// 8192-px texture limit can panic.
    #[test]
    fn oversized_thumbnail_is_typed() {
        let document = doc(8193, 1, 1, false);
        let media = FfmpegMediaEngine::legacy_fixture().unwrap();
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            solo(&document, &args(false), &media)
        }));
        let outcome = outcome.expect("an oversized thumbnail must refuse, not panic");
        assert!(
            matches!(
                outcome,
                Err(SoloError::SoloOverBudget {
                    limit: "render_side",
                    observed: 8193,
                    allowed: 8192
                })
            ),
            "{outcome:?}"
        );
    }

    /// A path-bearing render failure is bounded like a strip: the whole
    /// refusal fits R25 and stays typed, JSON-only.
    #[tokio::test(flavor = "multi_thread")]
    async fn error_response_obeys_budgets() {
        let fixture = GeneratedMedia::ffmpeg(
            "mo2-solo-offline",
            &[
                "-f",
                "lavfi",
                "-i",
                "color=c=red:s=64x32:r=30:d=0.1",
                "-c:v",
                "libx264",
                "-pix_fmt",
                "yuv420p",
            ],
            "mp4",
        );
        let media = FfmpegMediaEngine::legacy_fixture().unwrap();
        let mut asset = media.probe(fixture.path()).unwrap();
        asset.path = PathBuf::from(format!("/{}", "mo2-missing/".repeat(40_000)));
        let document = single_clip_document(asset);
        document.validate().unwrap();
        let (server, client) = mo2_solo_start(document).await;
        let arguments = json!({"expected_revision": 0, "clip_id": 1, "samples": 2});
        let result = invoke_capability(&client, "preview_solo", arguments).await;
        client.cancel().await.unwrap();
        server.shutdown();
        assert_eq!(result.is_error, Some(true));
        assert!(
            result
                .content
                .iter()
                .all(|block| block.as_image().is_none())
        );
        let body = result.structured_content.as_ref().unwrap();
        assert_eq!(body["code"], "solo_over_budget", "{body}");
        assert_eq!(body["applied"], false);
        let report = body.to_string().len();
        let wire = serde_json::to_vec(&result).unwrap().len();
        assert!(
            report <= 4 * 1024 && wire <= 1_056 * 1024,
            "{report} / {wire}"
        );
    }

    /// The registry serves `preview_solo` as an inspector with integer
    /// sample and clip arguments, a revision `$ref` and a context enum, and
    /// inspector-only discovery finds it.
    #[tokio::test(flavor = "multi_thread")]
    async fn registry_semantics() {
        let (server, client) = mo2_solo_start(Document::default()).await;
        let call = |name: &'static str, arguments: serde_json::Value| {
            let request = CallToolRequestParams::new(name)
                .with_arguments(arguments.as_object().unwrap().clone());
            client.call_tool(request)
        };
        let opened = call("get_capability", json!({"name": "preview_solo"}))
            .await
            .unwrap();
        let found = call(
            "search_capabilities",
            json!({"query": "clip solo", "kinds": ["inspector"]}),
        )
        .await
        .unwrap();
        client.cancel().await.unwrap();
        server.shutdown();

        let body = opened.structured_content.unwrap();
        assert_eq!(body["capability"]["kind"], "inspector", "{body}");
        assert_eq!(body["invocation"], "invoke_capability");
        let schema = &body["input_schema"];
        let properties = &schema["properties"];
        for (name, kind) in [
            ("clip_id", "integer"),
            ("samples", "integer"),
            ("full_res", "boolean"),
        ] {
            assert_eq!(properties[name]["type"], kind, "{name}: {schema}");
        }
        assert_eq!(properties["clip_id"]["format"], "uint64");
        assert_eq!(properties["samples"]["format"], "uint32");
        assert_eq!(
            properties["expected_revision"]["$ref"],
            "#/$defs/TimelineRevision"
        );
        assert_eq!(schema["$defs"]["TimelineRevision"]["type"], "integer");
        assert_eq!(
            properties["context"]["anyOf"],
            json!([{"$ref": "#/$defs/SoloContext"}, {"type": "null"}])
        );
        let variants: Vec<_> = (schema["$defs"]["SoloContext"]["oneOf"].as_array().unwrap())
            .iter()
            .map(|variant| (variant["type"].clone(), variant["const"].clone()))
            .collect();
        assert_eq!(
            variants,
            [
                (json!("string"), json!("isolated")),
                (json!("string"), json!("below"))
            ]
        );
        let found = found.structured_content.unwrap();
        let names: Vec<_> = (found["capabilities"].as_array().unwrap().iter())
            .map(|capability| (capability["name"].clone(), capability["kind"].clone()))
            .collect();
        assert!(
            names.contains(&(json!("preview_solo"), json!("inspector"))),
            "{found}"
        );
    }

    /// Review 3 (S1): an error body of exactly 4095/4096 bytes keeps its
    /// code, 4097 becomes the bounded `solo_over_budget`; ASCII, escaped
    /// and multi-byte UTF-8 bodies alike.
    #[test]
    fn new_refusal_exact_report_edges() {
        for escaped in ["", "\"\\\n\r\t", "é界"] {
            let base = SoloError::RenderFailed(escaped.repeat(20));
            let empty_size = base.body().to_string().len();
            for wanted in [4095, 4096, 4097] {
                let padding = "x".repeat(wanted - empty_size);
                let error = SoloError::RenderFailed(format!("{}{padding}", escaped.repeat(20)));
                assert_eq!(error.body().to_string().len(), wanted);
                let result = error.to_result();
                let body = result.structured_content.as_ref().unwrap();
                let code = if wanted > 4096 {
                    "solo_over_budget"
                } else {
                    "solo_render_failed"
                };
                assert_eq!(body["code"], code, "edge {wanted}, escaped {escaped:?}");
                assert!(body.to_string().len() <= 4096);
                assert!(serde_json::to_vec(&result).unwrap().len() <= 1_056 * 1024);
                assert_eq!(result.is_error, Some(true));
                assert!(result.content.iter().all(|b| b.as_image().is_none()));
            }
        }
    }

    /// Review 3 (S1): both axes, every mode and context, and the u32
    /// product edges refuse typed before the renderer is asked.
    #[test]
    fn new_render_side_all_modes_and_pair_products() {
        let proof = ProofDouble::default();
        let sides = [
            (8192, 1),
            (1, 8192),
            (8193, 1),
            (1, 8193),
            (65_535, 65_537),
            (65_536, 65_536),
            (65_537, 65_536),
            (u32::MAX, 1),
            (u32::MAX, u32::MAX),
        ];
        let contexts = [None, Some(SoloContext::Below), Some(SoloContext::Isolated)];
        for paired in [false, true] {
            for full_res in [false, true] {
                for context in contexts {
                    for (width, height) in sides {
                        let document = doc(width, height, 1, paired);
                        document.validate().unwrap();
                        let mut request = args(paired);
                        (request.full_res, request.context) = (full_res, context);
                        let before = proof.calls.lock().unwrap().len();
                        let outcome = solo(&document, &request, &proof);
                        if width.max(height) > 8192 {
                            assert!(
                                matches!(
                                    outcome,
                                    Err(SoloError::SoloOverBudget {
                                        limit: "render_side",
                                        ..
                                    })
                                ),
                                "{width}x{height}: {outcome:?}"
                            );
                            assert_eq!(proof.calls.lock().unwrap().len(), before);
                            continue;
                        }
                        let strip = outcome.unwrap();
                        mo2_assert_solo_budgets(&strip.to_result());
                        if full_res {
                            let rows = if paired { 2 } else { 1 };
                            assert_eq!(
                                (strip.image.width, strip.image.height),
                                (width, height * rows)
                            );
                        }
                    }
                }
            }
        }
    }

    /// A raw streamable-HTTP session, so a test sees the complete reply
    /// body and may choose the JSON-RPC request id.
    struct RawSession {
        client: reqwest::Client,
        endpoint: String,
        session: Option<reqwest::header::HeaderValue>,
    }

    impl RawSession {
        async fn open(server: &McpServer) -> Self {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(30))
                .build()
                .unwrap();
            let mut raw = Self {
                client,
                endpoint: server.endpoint().to_string(),
                session: None,
            };
            let init = raw
                .post(
                    &json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                        "protocolVersion": "2025-06-18",
                        "capabilities": {},
                        "clientInfo": {"name": "mo2-raw", "version": "1"}
                    }}),
                )
                .send()
                .await
                .unwrap();
            assert!(init.status().is_success(), "{init:?}");
            raw.session = init.headers().get("mcp-session-id").cloned();
            let _ = init.text().await.unwrap();
            let notice = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
            assert!(
                raw.post(&notice)
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .is_success()
            );
            raw
        }

        fn post(&self, body: &serde_json::Value) -> reqwest::RequestBuilder {
            let mut request = (self.client.post(&self.endpoint))
                .header("accept", "application/json, text/event-stream")
                .header("mcp-protocol-version", "2025-06-18")
                .json(body);
            if let Some(session) = &self.session {
                request = request.header("mcp-session-id", session.clone());
            }
            request
        }

        /// `preview_solo` through `invoke_capability` with request `id`:
        /// the complete HTTP body and its JSON-RPC message.
        async fn solo(
            &self,
            id: serde_json::Value,
            arguments: serde_json::Value,
        ) -> (usize, serde_json::Value) {
            self.invoke(id, "preview_solo", arguments).await
        }

        /// Capability `name` through `invoke_capability`, as [`Self::solo`].
        async fn invoke(
            &self,
            id: serde_json::Value,
            name: &str,
            arguments: serde_json::Value,
        ) -> (usize, serde_json::Value) {
            let params = json!({"name": "invoke_capability", "arguments": {
                "name": name, "arguments": arguments
            }});
            let body =
                json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params});
            let response = self.post(&body).send().await.unwrap();
            assert!(response.status().is_success(), "{response:?}");
            let raw = response.text().await.unwrap();
            let data = (raw.lines())
                .filter_map(|line| line.strip_prefix("data:"))
                .map(str::trim_start)
                .find(|line| line.starts_with('{'))
                .unwrap_or(raw.as_str());
            (raw.len(), serde_json::from_str(data).unwrap())
        }
    }

    /// Review 3 (B1): a malformed argument is refused with one fixed-size
    /// typed `InvalidParams`, never an echo of the input; the three bodies
    /// that used to land at 4095/4096/4097 bytes included.
    #[tokio::test(flavor = "multi_thread")]
    async fn new_invalid_argument_errors_are_bounded() {
        let (server, service) = mo2_solo_start(doc(2, 2, 1, false)).await;
        let raw = RawSession::open(&server).await;
        let mut replies = Vec::new();
        for (field, size) in [
            ("samples", 1_100_000),
            ("context", 1_100_000),
            ("clip_id", 1_100_000),
            ("full_res", 1_100_000),
            ("unknown_field", 1_100_000),
            ("samples", 4014),
            ("samples", 4015),
            ("samples", 4016),
        ] {
            let mut arguments = json!({"expected_revision": 0, "clip_id": 1, "samples": 2});
            if field == "unknown_field" {
                arguments[&"z".repeat(size)] = json!(1);
            } else {
                arguments[field] = json!("z".repeat(size));
            }
            let (bytes, message) = raw.solo(json!(replies.len() + 2), arguments).await;
            replies.push((bytes, message["error"].clone()));
        }
        service.cancel().await.unwrap();
        server.shutdown();
        for (bytes, error) in &replies {
            let json = error.to_string().len();
            assert!(json <= 4096 && *bytes <= 1_056 * 1024, "{json} / {bytes}");
        }
        let (bytes, error) = &replies[0];
        assert_eq!(error["code"], -32602, "{error}");
        assert_eq!(error["data"]["code"], "solo_invalid_arguments", "{error}");
        for (other_bytes, other) in &replies {
            assert_eq!(
                (other_bytes, other),
                (bytes, error),
                "one fixed-size refusal"
            );
        }
    }

    /// Review 3 (B2): the JSON-RPC envelope counts. A legal 60,000-byte
    /// string request id pushes the near-cap strip over R25, so it becomes
    /// the minimal typed refusal inside the budget; a numeric id still
    /// receives the strip, and both complete bodies obey the budget.
    #[tokio::test(flavor = "multi_thread")]
    async fn new_wire_budget_includes_string_request_id() {
        let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
        let proof = Arc::new(ProofDouble {
            noise: true,
            ..ProofDouble::default()
        });
        let core = Core::for_test(doc(440, 440, 1, false)).unwrap();
        let server = McpServer::start(core, media, proof).unwrap();
        let raw = RawSession::open(&server).await;
        let arguments = json!({"expected_revision": 0, "clip_id": 1, "full_res": true});
        let (numeric_bytes, numeric) = raw.solo(json!(7), arguments.clone()).await;
        let long_id = json!("i".repeat(60_000));
        let (string_bytes, string) = raw.solo(long_id.clone(), arguments).await;
        server.shutdown();

        let strip: CallToolResult = serde_json::from_value(numeric["result"].clone()).unwrap();
        assert_eq!(
            strip.is_error,
            Some(false),
            "{:?}",
            strip.structured_content
        );
        assert!(
            numeric_bytes + 60_000 > 1_056 * 1024,
            "the id alone tips it over"
        );
        let refusal: CallToolResult = serde_json::from_value(string["result"].clone()).unwrap();
        assert_eq!(string["id"], long_id);
        assert_eq!(refusal.is_error, Some(true));
        assert!(refusal.content.iter().all(|b| b.as_image().is_none()));
        let body = refusal.structured_content.unwrap();
        assert_eq!(body, json!({"code": "solo_over_budget"}));
        for bytes in [numeric_bytes, string_bytes] {
            assert!(bytes <= 1_056 * 1024, "complete body {bytes}");
        }
    }

    const WIRE: usize = kinewright_agent::SOLO_WIRE_BUDGET_BYTES;

    /// What the server's choke point measures for a reply that arrived as
    /// `message`: rmcp's own JSON-RPC serialization with the `resultType`
    /// a legacy session strips restored, plus the framing bound.
    fn measured(message: &serde_json::Value) -> usize {
        use rmcp::model::{ResultType, ServerJsonRpcMessage, ServerResult};
        let id = serde_json::from_value(message["id"].clone()).unwrap();
        let rebuilt = if message.get("error").is_some() {
            let error = serde_json::from_value(message["error"].clone()).unwrap();
            ServerJsonRpcMessage::error(error, Some(id))
        } else {
            let mut result: CallToolResult =
                serde_json::from_value(message["result"].clone()).unwrap();
            result.result_type = Some(ResultType::COMPLETE);
            ServerJsonRpcMessage::response(ServerResult::CallToolResult(result), id)
        };
        serde_json::to_vec(&rebuilt).unwrap().len() + kinewright_agent::SOLO_FRAMING_BYTES
    }

    /// The outcome a reply carries.
    fn outcome(message: &serde_json::Value) -> &'static str {
        let result = &message["result"];
        if message["error"]["data"]["code"] == "solo_invalid_arguments" {
            "invalid"
        } else if result["structuredContent"] == json!({"code": "solo_over_budget"}) {
            "minimal"
        } else if result["isError"] == false {
            "success"
        } else if result["structuredContent"]["code"] == "solo_clip_not_visible" {
            "not_visible"
        } else if (result["content"][0]["text"].as_str())
            .is_some_and(|text| text.starts_with("timeline revision conflict"))
        {
            "stale"
        } else {
            panic!("unexpected reply {message}")
        }
    }

    /// `preview_solo` arguments producing each outcome kind on `doc(2, 2, 1)`.
    fn outcome_arguments(kind: &str) -> serde_json::Value {
        let mut arguments = json!({"expected_revision": 0, "clip_id": 1, "samples": 2});
        match kind {
            "not_visible" => arguments["clip_id"] = json!(9),
            "stale" => arguments["expected_revision"] = json!(1),
            "invalid" => arguments["samples"] = json!("bad"),
            _ => {}
        }
        arguments
    }

    /// A string id whose JSON is exactly `bytes` long: `unit` (two JSON
    /// bytes each: two ASCII, escaped or two-byte UTF-8) padded with one
    /// ASCII byte.
    fn id_of(bytes: usize, unit: &str) -> serde_json::Value {
        let body = bytes - 2;
        let id = json!(format!("{}{}", unit.repeat(body / 2), "i".repeat(body % 2)));
        assert_eq!(id.to_string().len(), bytes);
        id
    }

    /// Final review (B1): every reply is measured as sent, and the only
    /// overrun ME4 leaves is an id whose JSON alone passes the budget less
    /// the minimal refusal: bytes on the wire never exceed the measure,
    /// and the measure never exceeds R25 below that residual edge.
    #[tokio::test(flavor = "multi_thread")]
    async fn final_request_id_residual_matrix() {
        let (server, service) = mo2_solo_start(doc(2, 2, 1, false)).await;
        let raw = RawSession::open(&server).await;
        let (_, small) = raw.solo(json!(""), outcome_arguments("stale")).await;
        let minimal = SoloError::minimal_result();
        let minimal_overhead = {
            let message = json!({"jsonrpc": "2.0", "id": "", "result": minimal});
            measured(&message) - 2
        };
        // ME4's arithmetic: a 175-byte message around the id, plus 128.
        assert_eq!(minimal_overhead, 175 + 128);
        assert!(minimal_overhead < measured(&small) - 2);
        let residual = WIRE - minimal_overhead;
        let mut violations = vec![];
        for kind in ["success", "not_visible", "stale", "invalid"] {
            for n in [
                0,
                1,
                4096,
                60_000,
                WIRE - 1024,
                WIRE - 512,
                WIRE - 256,
                residual - 3,
                residual - 2,
                residual - 1,
                WIRE - 128,
                WIRE - 2,
                WIRE - 1,
                WIRE,
                WIRE + 1,
            ] {
                let id = json!("i".repeat(n));
                let id_bytes = id.to_string().len();
                let (bytes, message) = raw.solo(id.clone(), outcome_arguments(kind)).await;
                assert_eq!(message["id"], id);
                let size = measured(&message);
                let sent = outcome(&message);
                if bytes > size || (id_bytes <= residual && size > WIRE) {
                    violations.push(format!("{kind} {sent}: id={id_bytes} {bytes}/{size}"));
                }
                if size > WIRE {
                    assert!(
                        size <= id_bytes + minimal_overhead,
                        "{kind} kept a larger reply"
                    );
                }
            }
        }
        service.cancel().await.unwrap();
        server.shutdown();
        assert!(violations.is_empty(), "{violations:?}");
    }

    /// N24 (B2): a panicking render reaches the client as fixed text with
    /// no payload, through ME4's choke point: bounded at the residual edge
    /// where the 2,000-byte payload used to pass R25.
    #[tokio::test(flavor = "multi_thread")]
    async fn final_panic_reply_is_fixed_and_bounded() {
        let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
        let proof = Arc::new(ProofDouble {
            panic_len: 2000,
            ..ProofDouble::default()
        });
        let core = Core::for_test(doc(2, 2, 1, false)).unwrap();
        let server = McpServer::start(core, media, proof).unwrap();
        let raw = RawSession::open(&server).await;
        let arguments = outcome_arguments("success");
        let (_, small) = raw.solo(json!(1), arguments.clone()).await;
        let error = small["error"].clone();
        assert_eq!(error["code"], -32603, "{small}");
        assert_eq!(error["message"], "tool call failed: handler panicked");
        assert!(error.get("data").is_none());
        for id_bytes in [2, WIRE - 304, WIRE - 303] {
            let id = id_of(id_bytes, "ii");
            let (bytes, message) = raw.solo(id.clone(), arguments.clone()).await;
            assert_eq!(message["id"], id);
            assert_eq!(message["error"], error, "id {id_bytes}");
            let size = measured(&message);
            assert!(
                bytes <= size && size <= WIRE,
                "id {id_bytes}: {bytes}/{size}"
            );
        }
        server.shutdown();
    }

    /// N24 (B2), the "every tool" half: a panicking non-solo capability
    /// (`import_media`'s probe) gets the same fixed text, never the payload.
    #[tokio::test(flavor = "multi_thread")]
    async fn final_non_solo_panic_is_fixed_text() {
        let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
        let proof = Arc::new(ProofDouble {
            panic_len: 2000,
            ..ProofDouble::default()
        });
        let core = Core::for_test(doc(2, 2, 1, false)).unwrap();
        let server = McpServer::start(core, media, proof).unwrap();
        let raw = RawSession::open(&server).await;
        let arguments = json!({"expected_revision": 0, "path": "/nonexistent/x.mp4"});
        let (bytes, message) = raw.invoke(json!(5), "import_media", arguments).await;
        server.shutdown();
        assert_eq!(message["id"], 5);
        assert_eq!(message["error"]["code"], -32603, "{message}");
        assert_eq!(
            message["error"]["message"],
            "tool call failed: handler panicked"
        );
        assert!(message["error"].get("data").is_none());
        assert!(bytes < 1024, "{bytes}");
    }

    /// A success reply's measure with its report's `elapsed_ms` (the one
    /// timing field any `preview_solo` reply carries) cut to one digit: the
    /// smallest this reply could have been.
    fn measured_floor(message: &serde_json::Value) -> usize {
        let mut message = message.clone();
        let report = &mut message["result"]["structuredContent"];
        if report.get("elapsed_ms").is_some() {
            report["elapsed_ms"] = json!(0);
        }
        measured(&message)
    }

    /// Final review (B1): ±1 around both edges of every outcome kind: its
    /// own reply at exactly R25, the minimal refusal one byte later, and
    /// the residual edge where even that stops fitting; escaped and UTF-8
    /// ids land on the same bytes. Each reply is judged by itself, with no
    /// retry: the non-success kinds carry no timing field and are exact,
    /// and both of their outcomes must be reached. A success reply's
    /// `elapsed_ms` can only be bounded, below by one digit and above by the
    /// digits of the request's own wall time, so success is judged per reply
    /// but its edges need not be reached (N24); the exact success edge is
    /// pinned without timing by `solo_bound_tests` in the server.
    #[tokio::test(flavor = "multi_thread")]
    async fn final_exact_wire_limit_edges_and_escaped_ids() {
        let (server, service) = mo2_solo_start(doc(2, 2, 1, false)).await;
        let raw = RawSession::open(&server).await;
        let minimal = SoloError::minimal_result();
        let minimal_overhead =
            measured(&json!({"jsonrpc": "2.0", "id": "", "result": minimal})) - 2;
        let mut cases = 0;
        let mut outcomes = std::collections::BTreeSet::new();
        for kind in ["success", "not_visible", "stale", "invalid"] {
            let timed = kind == "success";
            let (_, small) = raw.solo(json!(""), outcome_arguments(kind)).await;
            assert_eq!(outcome(&small), kind);
            // Exact for the untimed kinds; the one-digit floor for success.
            let own = measured_floor(&small) - 2;
            // `InvalidParams` is already smaller than the minimal refusal.
            let smallest = own <= minimal_overhead;
            assert_eq!(smallest, kind == "invalid", "{kind}");
            let units: &[&str] = if timed {
                &["ii", "é", "\"", "\n"]
            } else {
                &["ii"]
            };
            for (at, edge) in [WIRE - own, WIRE - minimal_overhead]
                .into_iter()
                .enumerate()
            {
                for id_bytes in [edge - 1, edge, edge + 1] {
                    for unit in units {
                        let id = id_of(id_bytes, unit);
                        let label = format!("{kind} id={id_bytes} unit={unit:?}");
                        let started = std::time::Instant::now();
                        let (bytes, message) = raw.solo(id.clone(), outcome_arguments(kind)).await;
                        let wall_ms = started.elapsed().as_millis();
                        assert_eq!(message["id"], id, "{label}");
                        let size = measured(&message);
                        assert!(bytes <= size, "{label}: wire {bytes} > {size}");
                        // The server's elapsed time nests inside the
                        // request's, so its digits bound the timing field.
                        let slack = if timed {
                            wall_ms.to_string().len() - 1
                        } else {
                            0
                        };
                        let sent = outcome(&message);
                        outcomes.insert((kind, at, id_bytes + 1 - edge, sent));
                        if sent == kind {
                            // Past R25 only in ME4's residual, when nothing
                            // smaller exists or even the refusal cannot fit.
                            let residual = smallest || id_bytes + minimal_overhead > WIRE;
                            assert!(size <= WIRE || residual, "{label}: {size} passed R25");
                            assert_eq!(measured_floor(&message), id_bytes + own, "{label}");
                            if timed {
                                let elapsed = message["result"]["structuredContent"]["elapsed_ms"]
                                    .as_u64()
                                    .unwrap();
                                assert!(u128::from(elapsed) <= wall_ms, "{label}");
                            } else {
                                assert_eq!(size, id_bytes + own, "{label}");
                            }
                        } else {
                            assert_eq!(sent, "minimal", "{label}");
                            assert!(!smallest, "{label}: substituted a larger reply");
                            assert_eq!(size, id_bytes + minimal_overhead, "{label}");
                            assert!(
                                id_bytes + own + slack > WIRE,
                                "{label}: substituted a reply that fit (slack {slack})"
                            );
                        }
                        cases += 1;
                    }
                }
            }
        }
        service.cancel().await.unwrap();
        server.shutdown();
        // Both outcomes are reached at every untimed kind's own edge: its
        // reply one byte below, the minimal refusal one byte past (`invalid`
        // excepted, being smaller than that refusal).
        for kind in ["not_visible", "stale", "invalid"] {
            assert!(outcomes.contains(&(kind, 0, 0, kind)), "{kind} -1");
            let past = if kind == "invalid" { kind } else { "minimal" };
            assert!(outcomes.contains(&(kind, 0, 2, past)), "{kind} +1");
            assert!(outcomes.contains(&(kind, 1, 2, past)), "{kind} residual +1");
        }
        assert_eq!(cases, 3 * 2 * (4 + 1 + 1 + 1));
    }

    /// Final review: every field's wrong type, a missing required field
    /// and large unknown keys are all the one fixed-size typed refusal.
    #[tokio::test(flavor = "multi_thread")]
    async fn final_invalid_field_type_matrix() {
        let (server, service) = mo2_solo_start(doc(2, 2, 1, false)).await;
        let raw = RawSession::open(&server).await;
        let mut replies = vec![];
        for field in [
            "expected_revision",
            "clip_id",
            "samples",
            "context",
            "full_res",
        ] {
            let mut values = vec![
                json!(null),
                json!([]),
                json!({}),
                json!(-1),
                json!(1.5),
                json!(true),
                json!("bad"),
            ];
            values.extend(
                [4095, 4096, 4097, WIRE - 1, WIRE, WIRE + 1].map(|n| json!("é\\\"".repeat(n / 4))),
            );
            for value in values {
                let valid = (field == "context" && value.is_null())
                    || (field == "full_res" && value.is_boolean());
                if !valid {
                    let mut arguments = outcome_arguments("success");
                    arguments[field] = value;
                    replies.push(raw.solo(json!(1), arguments).await);
                }
            }
        }
        for field in ["expected_revision", "clip_id"] {
            let mut arguments = outcome_arguments("success");
            arguments.as_object_mut().unwrap().remove(field);
            replies.push(raw.solo(json!(1), arguments).await);
        }
        for size in [4095, 4096, 4097, WIRE - 1, WIRE, WIRE + 1] {
            let mut arguments = outcome_arguments("success");
            arguments[&"z".repeat(size)] = json!(null);
            replies.push(raw.solo(json!(1), arguments).await);
        }
        service.cancel().await.unwrap();
        server.shutdown();
        assert_eq!(replies.len(), 71);
        for (bytes, message) in &replies {
            assert_eq!(message["error"]["code"], -32602, "{message}");
            assert_eq!(outcome(message), "invalid");
            assert!(*bytes < 4096, "{bytes}");
            assert_eq!(message, &replies[0].1, "one fixed-size refusal");
        }
    }

    /// Final review (S3): the report carries the caller's revision and one
    /// hash per row in before/after order, each the FNV-1a of exactly that
    /// cell's pixels; an inactive clip's cells are opaque neutral grey with
    /// no hashes.
    #[test]
    fn final_report_revision_hash_order_and_inactive_pixels() {
        let proof = ProofDouble {
            noise: true,
            ..ProofDouble::default()
        };
        let document = doc(3, 2, 12, true);
        let strip = preview_solo(&proof, TimelineRevision(1234), &document, &args(true)).unwrap();
        assert_eq!(strip.report["revision"], 1234);
        let hash = |bytes: &[u8]| {
            let mut n = 0xcbf2_9ce4_8422_2325_u64;
            for byte in bytes {
                n ^= u64::from(*byte);
                n = n.wrapping_mul(0x0100_0000_01b3);
            }
            format!("{n:016x}")
        };
        let width = strip.image.width as usize;
        for (column, sample) in strip.report["samples"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
        {
            for row in 0..2 {
                let mut pixels = vec![];
                for y in row * 2..row * 2 + 2 {
                    let start = (y * width + column * 3) * 4;
                    pixels.extend_from_slice(&strip.image.pixels[start..start + 12]);
                }
                assert_eq!(
                    sample["hashes"][row],
                    hash(&pixels),
                    "sample {column} row {row}"
                );
            }
        }
        let mut hidden = document.clone();
        hidden.tracks[1].clips[0].enabled = false;
        let strip = preview_solo(&proof, TimelineRevision(1234), &hidden, &args(true)).unwrap();
        assert!(
            strip
                .image
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|[r, g, b, a]| r == g && g == b && *r > 0 && *r < 255 && *a == 255)
        );
        assert!(
            strip.report["samples"]
                .as_array()
                .unwrap()
                .iter()
                .all(|sample| {
                    sample["active"] == false
                        && sample["reason"] == "clip_disabled"
                        && sample.get("hashes").is_none()
                })
        );
    }
}

/// Prepare and commit one plan. `expected` is the revision it is made at.
async fn mo3_commit(
    client: &RunningService<RoleClient, ()>,
    expected: u64,
    operations: serde_json::Value,
) -> String {
    let prepared = prepare_plan(client, expected, operations).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let committed = client
        .call_tool(commit_request(expected, &prepared))
        .await
        .unwrap();
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    committed.content[0].as_text().unwrap().text.clone()
}

/// What `get_composite_shot` says, and its centre pixel when it drew a frame.
async fn mo3_open_shot(
    client: &RunningService<RoleClient, ()>,
    arguments: serde_json::Value,
) -> (String, Option<[u8; 4]>) {
    let result = invoke_capability(client, "get_composite_shot", arguments).await;
    assert_eq!(result.is_error, Some(false), "{result:?}");
    let pixel = result
        .content
        .iter()
        .find_map(|block| block.as_image())
        .map(|png| {
            let image = image::load_from_memory(&BASE64.decode(&png.data).unwrap())
                .unwrap()
                .to_rgba8();
            image.get_pixel(image.width() / 2, image.height() / 2).0
        });
    (result.content[0].as_text().unwrap().text.clone(), pixel)
}

/// MO3: everything an agent does with a composite shot, over the real server:
/// make one from clips, look inside it, edit inside it, nest it, render it on
/// its own, break it apart, and put it all back.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn mo3_an_agent_makes_edits_nests_renders_and_undoes_composite_shots() {
    let original = mo2_solo_stack(
        Document {
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![
            mo2_solo_solid(1, [200, 20, 20], 12),
            mo2_solo_solid(2, [20, 200, 20], 12),
        ],
    );
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let confirmations = server.confirmations();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    // Make a shot from the green clip on top. The clip keeps its id.
    mo3_commit(
        &client,
        0,
        json!([{"op": "make_composite", "composite": 1, "name": "card", "clips": [2]}]),
    )
    .await;
    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    let state = &state.content[0].as_text().unwrap().text;
    assert!(state.contains("card"), "the shot is listed: {state}");
    let (inside, green) = mo3_open_shot(&client, json!({"composite": 1, "timecode": 5})).await;
    assert!(inside.contains("inside composite 1"), "{inside}");
    let green = green.unwrap();
    assert!(green[1] > 150 && green[0] < 90, "{green:?}");

    // The clip is not on the main timeline any more, and the refusal says so.
    let missing = prepare_plan(
        &client,
        1,
        json!([{"op": "set_solid_color", "clip": 2, "color": {"r": 0, "g": 0, "b": 255}}]),
    )
    .await;
    assert_eq!(missing.is_error, Some(true));
    let text = &missing.content[0].as_text().unwrap().text;
    assert!(
        text.contains("composite") && text.contains("in_composite"),
        "{text}"
    );
    let solo = invoke_capability(
        &client,
        "preview_solo",
        json!({"expected_revision": 1, "clip_id": 2}),
    )
    .await;
    assert_eq!(solo.is_error, Some(true));
    assert!(
        solo.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("clip 2 is inside composite shot 1")
    );

    // Edit inside it.
    let applied = mo3_commit(
        &client,
        1,
        json!([{"op": "in_composite", "composite": 1, "operation":
            {"op": "set_solid_color", "clip": 2, "color": {"r": 20, "g": 20, "b": 200}}}]),
    )
    .await;
    assert!(
        applied.contains("set_solid_color in composite 1"),
        "{applied}"
    );
    let (_, blue) = mo3_open_shot(&client, json!({"composite": 1, "timecode": 5})).await;
    let blue = blue.unwrap();
    assert!(blue[2] > 150 && blue[1] < 90, "{blue:?}");

    // Nest it in a second shot, built in the same plan.
    let track = query_document(&core).next_track_id().unwrap().0;
    mo3_commit(
        &client,
        2,
        json!([
            {"op": "add_composite", "composite": 2, "name": "outer"},
            {"op": "in_composite", "composite": 2, "operation":
                {"op": "add_track", "track": {"id": track, "kind": "Video", "clips": []}}},
            {"op": "in_composite", "composite": 2, "operation":
                {"op": "add_composite_clip", "track": track, "composite": 1,
                 "at": 0, "source": {"start": 0, "end": 12}}},
        ]),
    )
    .await;
    let (outer, nested) = mo3_open_shot(&client, json!({"composite": 2, "timecode": 5})).await;
    assert!(outer.contains("inside composite 2"), "{outer}");
    let nested = nested.unwrap();
    assert!(nested[2] > 150 && nested[1] < 90, "{nested:?}");
    let (_, unasked) = mo3_open_shot(&client, json!({"composite": 2})).await;
    assert_eq!(unasked, None, "no frame unless asked for");
    let cycle = prepare_plan(
        &client,
        3,
        json!([{"op": "in_composite", "composite": 1, "operation":
            {"op": "add_composite_clip", "track": 1, "composite": 2,
             "at": 0, "source": {"start": 0, "end": 12}}}]),
    )
    .await;
    assert_eq!(cycle.is_error, Some(true), "a shot cannot contain itself");

    // Deleting inside a shot asks the person, exactly as outside one.
    let delete = prepare_plan(
        &client,
        3,
        json!([{"op": "in_composite", "composite": 1, "operation":
            {"op": "delete_clip", "clip": 2}}]),
    )
    .await;
    assert_eq!(delete.is_error, Some(false), "{delete:?}");
    let before = query_document(&core);
    let reject = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(request) = confirmations.pending_requests().into_iter().next() {
                assert!(
                    request.description.starts_with("Plan removes 1 clip"),
                    "{}",
                    request.description
                );
                assert!(confirmations.reject(request.id, "keep it"));
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "no confirmation was asked for"
            );
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
    };
    let (refused, ()) = tokio::join!(client.call_tool(commit_request(3, &delete)), reject);
    assert_eq!(refused.unwrap().is_error, Some(true));
    assert_eq!(query_document(&core), before);

    // Break it apart on the main timeline. The shot stays in the project.
    let shown = before.tracks[1].clips[0].id.0;
    mo3_commit(
        &client,
        3,
        json!([{"op": "break_composite", "clips": [shown]}]),
    )
    .await;
    let broken = query_document(&core);
    assert!(
        broken
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .all(|clip| clip.content.composite().is_none())
    );
    assert!(broken.has_composite(kinewright_core::CompositeId(1)));

    // Four plans, four undos.
    for _ in 0..4 {
        let _ = core.request(Command::Undo).unwrap();
    }
    assert_eq!(query_document(&core), original);

    client.cancel().await.unwrap();
    server.shutdown();
}

// One word is complete from the start, but a longer name needs frame 6.
fn guest_reveal() -> kinewright_core::AutomationCurve {
    use kinewright_core::{AutomationCurve, Keyframe, KeyframeInterpolation};

    AutomationCurve {
        motion: None,
        keyframes: [(0, 1), (6, 2)]
            .into_iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn graphic_copy_prepares_independent_words_and_color_on_the_inspected_revision() {
    use kinewright_core::{ClipContent, CompositeId, Title};

    let title = Title {
        text: "Original".into(),
        words_revealed_curve: Some(Box::new(guest_reveal())),
        fade_in_frames: TimeCode(3),
        fade_out_frames: TimeCode(4),
        ..Title::default()
    };
    let document = mo2_solo_stack(
        Document {
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![
            mo2_solo_solid(1, [200, 20, 20], 12),
            mo2_solo_clip(2, ClipContent::Title(title), 12),
        ],
    );
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    mo3_commit(
        &client,
        0,
        json!([{"op":"make_composite","composite":1,"name":"Guest","clips":[1,2]}]),
    )
    .await;
    let original = query_document(&core);
    let (inside, _) = mo3_open_shot(&client, json!({"composite":1})).await;
    assert!(
        inside.contains("Original") && inside.contains("#c81414"),
        "{inside}"
    );

    let args = json!({
        "expected_revision":1,"composite":1,"name":"Guest two","at":25,"duration":20,
        "fields":[{"clip":2,"text":"Robin Wu"},{"clip":1,"color":{"r":12,"g":23,"b":34}}]
    });
    let mut wrong = args.clone();
    wrong["fields"][0]["clip"] = json!(1);
    let rejected = invoke_capability(&client, "plan_graphic_copy", wrong).await;
    assert_eq!(rejected.is_error, Some(true), "{rejected:?}");
    let mut short = args.clone();
    short["duration"] = json!(1);
    let refused = invoke_capability(&client, "plan_graphic_copy", short).await;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    let prepared = invoke_capability(&client, "plan_graphic_copy", args.clone()).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert_eq!(query_document(&core), original);
    let body = prepared.structured_content.unwrap();
    let placement = &body["placement"];
    assert_eq!(placement["at"], 25);
    assert_eq!(placement["duration"], 20);
    assert_eq!(body["source_hold"]["start"], 6);
    assert_eq!(body["source_hold"]["end_exclusive"], 8);
    assert_eq!(body["source_hold"]["minimum_duration"], 11);
    assert_ne!(placement["composite"], 1);
    au5_commit_prepared(&client, &body).await;

    let after = query_document(&core);
    assert_eq!(
        original.composite(CompositeId(1)),
        after.composite(CompositeId(1))
    );
    let placed = after
        .clip(ClipId(placement["clip"].as_u64().unwrap()))
        .unwrap();
    assert_eq!(placed.timeline_start, TimeCode(25));
    assert_eq!(placed.source_range, TimeCode::ZERO..TimeCode(20));
    let copy_id = CompositeId(placement["composite"].as_u64().unwrap());
    assert_eq!(after.composite(copy_id).unwrap().duration, TimeCode(20));
    assert_eq!(placed.content, ClipContent::Composite(copy_id));
    let (copy, _) = mo3_open_shot(&client, json!({"composite": placement["composite"]})).await;
    assert!(
        copy.contains("Robin Wu") && copy.contains("#0c1722"),
        "{copy}"
    );
    let stale = invoke_capability(&client, "plan_graphic_copy", args).await;
    assert_eq!(stale.is_error, Some(true));
    assert!(
        stale.content[0]
            .as_text()
            .unwrap()
            .text
            .to_lowercase()
            .contains("revision")
    );
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), original);

    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn a_built_in_graphic_is_listed_and_placed_filled_in_as_one_undo() {
    let document = Document {
        resolution: (1_080, 1_920),
        ..Document::default()
    };
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let original = query_document(&core);

    let listed = invoke_capability(&client, "list_graphics", json!({})).await;
    assert_eq!(listed.is_error, Some(false), "{listed:?}");
    let listed = listed.structured_content.unwrap();
    assert_eq!(listed["resolution"], json!([1_080, 1_920]));
    let graphics = listed["graphics"].as_array().unwrap();
    assert_eq!(graphics.len(), 6);
    let lower_third = &graphics[0];
    assert_eq!(lower_third["graphic"], "lower_third");
    assert_eq!(lower_third["fields"][0]["name"], "Name");
    assert!(lower_third["minimum_duration"].as_i64() < lower_third["duration"].as_i64());

    let args = json!({
        "expected_revision":0, "graphic":"lower_third", "at":25, "duration":120,
        "fields":[{"name":"Name","text":"Robin Wu"},{"name":"Accent","color":{"r":12,"g":23,"b":34}}]
    });
    let mut unknown = args.clone();
    let surname = "Surname".repeat(1_000);
    unknown["fields"][0]["name"] = json!(surname);
    let mut crowded = args.clone();
    crowded["fields"] = json!(vec![json!({"name":"Name","text":"Robin Wu"}); 5]);
    for (request, reason) in [(unknown, "list_graphics"), (crowded, "has 4 fields")] {
        let refused = invoke_capability(&client, "plan_graphic", request).await;
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        let refused = refused.content[0].as_text().unwrap().text.clone();
        assert!(refused.contains(reason), "{refused}");
        assert!(!refused.contains("Surname"), "the name is not repeated");
    }

    let prepared = invoke_capability(&client, "plan_graphic", args.clone()).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert_eq!(query_document(&core), original, "a plan edits nothing");
    let body = prepared.structured_content.unwrap();
    assert_eq!(body["placement"]["at"], 25);
    assert_eq!(body["placement"]["duration"], 120);
    assert_eq!(body["placeholder_text"], json!(["Role"]));
    assert!(body.get("tight_text").is_none());
    au5_commit_prepared(&client, &body).await;

    let (inside, _) = mo3_open_shot(
        &client,
        json!({"composite": body["placement"]["composite"]}),
    )
    .await;
    assert!(
        inside.contains("Robin Wu") && inside.contains("#0c1722"),
        "{inside}"
    );
    let stale = invoke_capability(&client, "plan_graphic", args).await;
    assert_eq!(stale.is_error, Some(true));
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), original);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// Shot 1 at revision 1, made of a solid as clip 1, a short name on the left as
/// clip 2 and scores on the right of the same row from clip 3 up. The name is
/// the only editable field and its label needs escaping. Scores with `rise` keys
/// for their height in percent leave the row, or enter it.
async fn name_beside_scores(
    scores: u64,
    rise: Option<[(i64, i64); 2]>,
) -> (
    Core,
    McpServer,
    RunningService<RoleClient, ()>,
    serde_json::Value,
) {
    use kinewright_core::{ClipContent, Title, TitleAlignment};

    let title = |text: &str, alignment| {
        ClipContent::Title(Title {
            text: text.into(),
            alignment,
            fade_in_frames: TimeCode(3),
            fade_out_frames: TimeCode(4),
            ..Title::default()
        })
    };
    let mut clips = vec![
        mo2_solo_solid(1, [200, 20, 20], 12),
        mo2_solo_clip(2, title("Al", TitleAlignment::Left), 12),
    ];
    clips.extend(
        (3..3 + scores)
            .map(|id| mo2_solo_clip(id, title("Score 88 to 84", TitleAlignment::Right), 12)),
    );
    if let Some(keys) = rise {
        let keys = keys.map(|(at, value)| json!({"at":at,"value":value,"interpolation":"linear"}));
        let effect = json!({"id":1,"name":"transform","parameters":{},
            "keyframes":{"y_percent":{"keyframes":keys}}});
        for clip in &mut clips[2..] {
            clip.effects = vec![serde_json::from_value(effect.clone()).unwrap()];
        }
    }
    let ids: Vec<_> = clips.iter().map(|clip| clip.id).collect();
    let document = mo2_solo_stack(
        Document {
            duration: TimeCode(12),
            ..Document::default()
        },
        clips,
    );
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    mo3_commit(
        &client,
        0,
        json!([
            {"op":"make_composite","composite":1,"name":"Guest","clips":ids},
            {"op":"set_template_fields","composite":1,
                "fields":{"selected":[{"clip":2,"name":"Guest \"A\"\u{202e}"}]}}
        ]),
    )
    .await;
    let args = json!({
        "expected_revision":1,"composite":1,"name":"Guest two","at":25,"duration":20,
        "fields":[{"clip":2,"text":LONG_NAME}]
    });
    (core, server, client, args)
}

/// Long enough to fill the row at any type size, so it always meets a score.
const LONG_NAME: &str =
    "Maximiliana Featherstonehaugh Adeyemi Vandenberg Castellanos of Northumberland";

/// MO6: an agent hears that new words may run over a fixed title before it
/// commits, and can still commit.
#[tokio::test(flavor = "multi_thread")]
async fn graphic_copy_warns_of_overlapping_text_before_it_is_committed() {
    use kinewright_core::{ClipContent, CompositeId};

    let (core, server, client, args) = name_beside_scores(1, None).await;
    let original = query_document(&core);

    let mut short = args.clone();
    short["fields"][0]["text"] = json!("Bo");
    let clean = invoke_capability(&client, "plan_graphic_copy", short).await;
    assert_eq!(clean.is_error, Some(false), "{clean:?}");
    let body = clean.structured_content.unwrap();
    assert!(body.get("text_overlaps").is_none(), "{body}");
    assert!(body.get("text_overlaps_total").is_none(), "{body}");
    assert!(!clean.content[0].as_text().unwrap().text.contains("overlap"));

    let warned = invoke_capability(&client, "plan_graphic_copy", args).await;
    assert_eq!(warned.is_error, Some(false), "{warned:?}");
    assert_eq!(query_document(&core), original);
    let body = warned.structured_content.unwrap();
    let at = &body["source_hold"]["start"];
    assert!(at.as_i64().unwrap() > 0, "{body}");
    // The label reads as `get_composite_shot` prints it.
    let label = r#"Guest \"A\"\u{202e}"#;
    assert_eq!(
        body["text_overlaps"],
        json!([{"first":2,"first_label":"Guest \"A\"\u{202e}","second":3,"second_label":"Layer 3","at":at}])
    );
    assert!(body.get("text_overlaps_total").is_none(), "{body}");
    let text = &warned.content[0].as_text().unwrap().text;
    assert!(
        text.contains(&format!(
            "At frame {at} of the copy, the text boxes for \"{label}\" (original clip 2) and \"Layer 3\" (original clip 3) overlap more"
        )),
        "{text}"
    );
    for private in [LONG_NAME, "Score 88"] {
        assert!(!text.contains(private), "{text}");
        assert!(!body["text_overlaps"].to_string().contains(private));
    }
    let (inside, _) = mo3_open_shot(&client, json!({"composite":1})).await;
    assert!(inside.contains(&format!("name=\"{label}\"")), "{inside}");

    au5_commit_prepared(&client, &body).await;
    let after = query_document(&core);
    assert_eq!(
        after.composite(CompositeId(1)),
        original.composite(CompositeId(1))
    );
    let copy = CompositeId(body["placement"]["composite"].as_u64().unwrap());
    assert!(
        after
            .composite(copy)
            .unwrap()
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .any(|clip| matches!(
                &clip.content,
                ClipContent::Title(title) if title.text.as_ref() == LONG_NAME
            ))
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

/// MO6: a crowded shot lists the first four pairs and says how many there are.
#[tokio::test(flavor = "multi_thread")]
async fn graphic_copy_bounds_the_overlapping_pairs_it_lists() {
    let (core, server, client, args) = name_beside_scores(10, None).await;
    let original = query_document(&core);
    let warned = invoke_capability(&client, "plan_graphic_copy", args).await;
    assert_eq!(warned.is_error, Some(false), "{warned:?}");
    let text = &warned.content[0].as_text().unwrap().text;
    assert!(text.contains("Listed the first 4 of 10 pairs."), "{text}");
    let body = warned.structured_content.unwrap();
    assert_eq!(body["text_overlaps_total"], 10);
    let pairs = body["text_overlaps"].as_array().unwrap();
    assert_eq!(pairs.len(), 4);
    // Scores already share their place in the original, so only pairs with the
    // edited name count.
    assert!(pairs.iter().all(|pair| pair["first"] == 2), "{pairs:?}");
    assert_eq!(query_document(&core), original);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// MO6: scores that leave the row before the copy holds still are reported at the
/// frame where they meet the new name, with the same limit on the list.
#[tokio::test(flavor = "multi_thread")]
async fn graphic_copy_warns_of_text_that_overlaps_only_while_it_moves() {
    let (core, server, client, args) = name_beside_scores(5, Some([(2, 0), (5, -40)])).await;
    let original = query_document(&core);
    let mut short = args.clone();
    short["fields"][0]["text"] = json!("Bo");
    let clean = invoke_capability(&client, "plan_graphic_copy", short).await;
    let body = clean.structured_content.unwrap();
    assert!(body.get("text_overlaps").is_none(), "{body}");

    let warned = invoke_capability(&client, "plan_graphic_copy", args).await;
    assert_eq!(warned.is_error, Some(false), "{warned:?}");
    let body = warned.structured_content.unwrap();
    assert_eq!(body["source_hold"]["start"], 5, "{body}");
    assert_eq!(body["text_overlaps_total"], 5, "{body}");
    let pairs = body["text_overlaps"].as_array().unwrap();
    assert_eq!(pairs.len(), 4);
    for (pair, second) in pairs.iter().zip(3..) {
        assert_eq!(
            (&pair["first"], &pair["second"]),
            (&json!(2), &json!(second))
        );
        assert!((1..5).contains(&pair["at"].as_i64().unwrap()), "{pair}");
    }
    let text = &warned.content[0].as_text().unwrap().text;
    let at = &pairs[0]["at"];
    assert!(
        text.contains(&format!("At frame {at} of the copy")),
        "{text}"
    );
    assert!(text.contains("Listed the first 4 of 5 pairs."), "{text}");

    au5_commit_prepared(&client, &body).await;
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), original);
    client.cancel().await.unwrap();
    server.shutdown();
}

async fn guest_graphic() -> (Core, McpServer, RunningService<RoleClient, ()>) {
    use kinewright_core::{ClipContent, Title};

    let title = |text: &str| {
        ClipContent::Title(Title {
            text: text.into(),
            fade_in_frames: TimeCode(8),
            fade_out_frames: TimeCode(8),
            ..Title::default()
        })
    };
    let document = mo2_solo_stack(
        Document {
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![
            mo2_solo_solid(1, [200, 20, 20], 12),
            mo2_solo_clip(2, title("Original name"), 12),
            mo2_solo_clip(3, title("Studio logo"), 12),
        ],
    );
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    (core, server, client)
}

/// MO6: an agent names the editable layers of a shot, reads them back, and
/// copies keep them. A layer left out is fixed.
#[tokio::test(flavor = "multi_thread")]
#[allow(clippy::too_many_lines)]
async fn template_fields_are_named_inspected_enforced_and_kept_by_copies() {
    use kinewright_core::{ClipContent, CompositeId, TemplateField, TemplateFields};

    let (core, server, client) = guest_graphic().await;
    let fields_of = |id: u64| {
        query_document(&core)
            .composite(CompositeId(id))
            .unwrap()
            .template_fields
            .clone()
    };
    mo3_commit(
        &client,
        0,
        json!([{"op":"make_composite","composite":1,"name":"Guest","clips":[1,2,3]}]),
    )
    .await;
    let (inside, _) = mo3_open_shot(&client, json!({"composite":1})).await;
    assert!(inside.contains("template_fields=all"), "{inside}");

    let configure = |fields: serde_json::Value| json!([{"op":"set_template_fields","composite":1,"fields":fields}]);
    for refused in [
        json!([{"op":"set_template_fields","composite":1}]),
        configure(json!({"selected":[{"clip":2,"name":"Speaker"},{"clip":3,"name":"speaker"}]})),
        configure(json!({"selected":[{"clip":99,"name":"Speaker"}]})),
    ] {
        let result = prepare_plan(&client, 1, refused.clone()).await;
        assert_eq!(result.is_error, Some(true), "{refused}");
    }
    let applied = mo3_commit(
        &client,
        1,
        configure(json!({"selected":[
            {"clip":2,"name":"Speaker"},{"clip":1,"name":"Accent colour"}
        ]})),
    )
    .await;
    assert!(applied.contains("set_template_fields"), "{applied}");
    let named = |speaker, accent| {
        TemplateFields::Selected(
            [(speaker, "Speaker"), (accent, "Accent colour")]
                .map(|(clip, name)| TemplateField {
                    clip,
                    name: name.into(),
                    outline: false,
                })
                .into(),
        )
    };
    let source = named(ClipId(2), ClipId(1));
    assert_eq!(fields_of(1), source);
    let (inside, _) = mo3_open_shot(&client, json!({"composite":1})).await;
    assert!(
        inside.contains(
            "template_fields=2\n  field clip=2 text name=\"Speaker\"\n  field clip=1 color name=\"Accent colour\"\n"
        ),
        "{inside}"
    );
    assert!(inside.contains("Studio logo"), "{inside}");

    let copy = |fields: serde_json::Value| json!({"expected_revision":2,"composite":1,"name":"Guest two","at":25,"fields":fields});
    let hidden = copy(json!([{"clip":3,"text":"Other logo"}]));
    let refused = invoke_capability(&client, "plan_graphic_copy", hidden).await;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    let speaker = copy(json!([{"clip":2,"text":"Robin Wu"}]));
    let prepared = invoke_capability(&client, "plan_graphic_copy", speaker).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert!(
        prepared.content[0]
            .as_text()
            .unwrap()
            .text
            .contains("no still part"),
        "{prepared:?}"
    );
    let body = prepared.structured_content.unwrap();
    assert_eq!(body["placement"]["duration"], 12);
    assert_eq!(body.get("source_hold"), Some(&serde_json::Value::Null));
    au5_commit_prepared(&client, &body).await;
    let copied = body["placement"]["composite"].as_u64().unwrap();
    let after = query_document(&core);
    let layer = |wanted: &dyn Fn(&ClipContent) -> bool| {
        after
            .composite(CompositeId(copied))
            .unwrap()
            .tracks
            .iter()
            .flat_map(|track| &track.clips)
            .find(|clip| wanted(&clip.content))
            .unwrap()
            .id
    };
    let copied_speaker = layer(
        &|content| matches!(content, ClipContent::Title(title) if title.text.as_ref() == "Robin Wu"),
    );
    let copied_accent = layer(&|content| matches!(content, ClipContent::Solid(_)));
    layer(
        &|content| matches!(content, ClipContent::Title(title) if title.text.as_ref() == "Studio logo"),
    );
    assert_ne!(copied_speaker, ClipId(2));
    assert_eq!(fields_of(copied), named(copied_speaker, copied_accent));
    assert_eq!(fields_of(1), source);

    // An edit made after the plan was prepared leaves the fields alone.
    let stale = prepare_plan(&client, 3, configure(json!("all"))).await;
    assert_eq!(stale.is_error, Some(false), "{stale:?}");
    mo3_commit(
        &client,
        3,
        json!([{"op":"rename_composite","composite":1,"name":"Host"}]),
    )
    .await;
    let committed = client.call_tool(commit_request(3, &stale)).await.unwrap();
    assert_eq!(committed.is_error, Some(true), "{committed:?}");
    let late = prepare_plan(&client, 3, configure(json!("all"))).await;
    assert_eq!(late.is_error, Some(true), "{late:?}");
    assert_eq!(fields_of(1), source);

    mo3_commit(&client, 4, configure(json!("all"))).await;
    assert_eq!(fields_of(1), TemplateFields::All);
    core.request(Command::Undo).unwrap();
    assert_eq!(fields_of(1), source);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// Shot 1 at revision 1: a solid as clip 1 and titles as clips 2 and 3. Its
/// author offers clip 2 as Speaker and clip 1 as Accent, and keeps clip 3 fixed.
async fn speaker_and_accent_template() -> (Core, McpServer, RunningService<RoleClient, ()>) {
    let (core, server, client) = guest_graphic().await;
    mo3_commit(
        &client,
        0,
        json!([
            {"op":"make_composite","composite":1,"name":"Guest","clips":[1,2,3]},
            {"op":"set_template_fields","composite":1,"fields":{"selected":[
                {"clip":2,"name":"Speaker"},{"clip":1,"name":"Accent"}
            ]}}
        ]),
    )
    .await;
    (core, server, client)
}

/// The titles and the solid colors of a shot, each from the bottom track up.
fn shot_words_and_colors(document: &Document, shot: u64) -> (Vec<String>, Vec<[u8; 3]>) {
    use kinewright_core::{ClipContent, CompositeId};

    let (mut words, mut colors) = (Vec::new(), Vec::new());
    let shot = document.composite(CompositeId(shot)).unwrap();
    for clip in shot.tracks.iter().flat_map(|track| &track.clips) {
        match &clip.content {
            ClipContent::Title(title) => words.push(title.text.to_string()),
            ClipContent::Solid(color) => colors.push([color.r, color.g, color.b]),
            other => panic!("unexpected layer {other:?}"),
        }
    }
    (words, colors)
}

/// An entry of the wrong shape fails to decode and any other bad entry is
/// refused by the planner. Neither may change the project.
async fn assert_graphic_copy_refused(
    core: &Core,
    client: &RunningService<RoleClient, ()>,
    arguments: &serde_json::Value,
) {
    let before = query_document(core);
    let call = json!({"name": "plan_graphic_copy", "arguments": arguments});
    let result = client
        .call_tool(
            CallToolRequestParams::new("invoke_capability")
                .with_arguments(call.as_object().unwrap().clone()),
        )
        .await;
    match result {
        Ok(result) => assert_eq!(result.is_error, Some(true), "{arguments}: {result:?}"),
        Err(rmcp::ServiceError::McpError(error)) => assert_eq!(
            error.code,
            rmcp::model::ErrorCode::INVALID_PARAMS,
            "{arguments}: {error:?}"
        ),
        Err(error) => panic!("{arguments}: {error:?}"),
    }
    assert_eq!(query_document(core), before, "{arguments}");
}

/// MO6: the names an author gave the fields work on the template and on a copy
/// of a copy, where every layer has a new id.
#[tokio::test(flavor = "multi_thread")]
async fn graphic_copies_take_authored_field_names_after_layers_are_renumbered() {
    use kinewright_core::{CompositeId, TemplateFields};

    let (core, server, client) = speaker_and_accent_template().await;
    let field_clip = |shot: u64, wanted: &str| {
        let document = query_document(&core);
        let TemplateFields::Selected(fields) = &document
            .composite(CompositeId(shot))
            .unwrap()
            .template_fields
        else {
            panic!("shot {shot} has no named fields");
        };
        fields
            .iter()
            .find(|field| field.name == wanted)
            .unwrap()
            .clip
    };
    let original = query_document(&core);

    let first = json!({
        "expected_revision":1,"composite":1,"name":"Guest two","at":25,
        "fields":[{"name":"ACCENT","color":{"r":1,"g":2,"b":3}},{"name":"speaker","text":"Ada"}]
    });
    let prepared = invoke_capability(&client, "plan_graphic_copy", first).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert_eq!(query_document(&core), original);
    let body = prepared.structured_content.unwrap();
    au5_commit_prepared(&client, &body).await;
    let copy = body["placement"]["composite"].as_u64().unwrap();
    let copied = query_document(&core);
    assert_eq!(
        shot_words_and_colors(&copied, copy),
        (
            vec!["Ada".to_owned(), "Studio logo".to_owned()],
            vec![[1, 2, 3]]
        )
    );
    assert_eq!(
        copied.composite(CompositeId(1)),
        original.composite(CompositeId(1))
    );

    // Copy the copy with the same name for one layer and the new id for another.
    let accent = field_clip(copy, "Accent");
    assert_ne!(field_clip(copy, "Speaker"), ClipId(2));
    assert_ne!(accent, ClipId(1));
    let mut second = json!({
        "expected_revision":1,"composite":copy,"name":"Guest three","at":40,
        "fields":[{"name":"Speaker","text":"Grace"},{"clip":accent,"color":{"r":4,"g":5,"b":6}}]
    });
    // Only the revision is wrong here.
    assert_graphic_copy_refused(&core, &client, &second).await;
    second["expected_revision"] = json!(2);
    let prepared = invoke_capability(&client, "plan_graphic_copy", second).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert_eq!(query_document(&core), copied);
    let body = prepared.structured_content.unwrap();
    au5_commit_prepared(&client, &body).await;
    let copy_of_copy = body["placement"]["composite"].as_u64().unwrap();
    let after = query_document(&core);
    assert_eq!(
        shot_words_and_colors(&after, copy_of_copy),
        (
            vec!["Grace".to_owned(), "Studio logo".to_owned()],
            vec![[4, 5, 6]]
        )
    );
    assert_ne!(
        field_clip(copy_of_copy, "Speaker"),
        field_clip(copy, "Speaker")
    );
    for source in [1, copy] {
        assert_eq!(
            after.composite(CompositeId(source)),
            copied.composite(CompositeId(source))
        );
    }

    client.cancel().await.unwrap();
    server.shutdown();
}

/// MO6: a name reaches only the field its author gave that name, and one entry
/// means one layer and one value.
#[tokio::test(flavor = "multi_thread")]
async fn graphic_copies_refuse_field_names_that_do_not_pick_one_authored_field() {
    let (core, server, client) = speaker_and_accent_template().await;
    let copy = |revision: u64, fields: serde_json::Value| json!({"expected_revision":revision,"composite":1,"name":"Guest two","at":25,"fields":fields});
    let color = json!({"r":1,"g":2,"b":3});

    let bad_name = copy(
        1,
        json!([{"name":"Speaker","text":"Ada"},{"name":"Score","text":"2"}]),
    );
    let refused = invoke_capability(&client, "plan_graphic_copy", bad_name).await;
    assert_eq!(refused.is_error, Some(true));
    assert!(au6_error_text(&refused).contains("fields[1]"));
    for fields in [
        // A label made up for a fixed layer.
        json!([{"name":"Layer 3","text":"Ada"}]),
        // The Kelvin sign is a k only when Unicode case is folded.
        json!([{"name":"Spea\u{212a}er","text":"Ada"}]),
        // The wrong kind of value.
        json!([{"name":"Speaker","color":color}]),
        json!([{"name":"Accent","text":"Ada"}]),
        // The same layer twice.
        json!([{"name":"Speaker","text":"Ada"},{"clip":2,"text":"Grace"}]),
        json!([{"name":"Speaker","text":"Ada"},{"name":"SPEAKER","text":"Grace"}]),
        // Two selectors, even when they agree, or two values.
        json!([{"clip":2,"name":"Speaker","text":"Ada"}]),
        json!([{"name":"Speaker","text":"Ada","color":color}]),
    ] {
        assert_graphic_copy_refused(&core, &client, &copy(1, fields)).await;
    }

    // The same request with a good name is accepted, so the fields were at fault.
    let speaker = json!([{"name":"Speaker","text":"Ada"}]);
    let accepted = invoke_capability(&client, "plan_graphic_copy", copy(1, speaker.clone())).await;
    assert_eq!(accepted.is_error, Some(false), "{accepted:?}");

    // Without a list from the author there are no names, though ids still work.
    mo3_commit(
        &client,
        1,
        json!([{"op":"set_template_fields","composite":1,"fields":"all"}]),
    )
    .await;
    assert_graphic_copy_refused(&core, &client, &copy(2, speaker)).await;
    let by_clip = copy(2, json!([{"clip":2,"text":"Ada"}]));
    let accepted = invoke_capability(&client, "plan_graphic_copy", by_clip).await;
    assert_eq!(accepted.is_error, Some(false), "{accepted:?}");

    client.cancel().await.unwrap();
    server.shutdown();
}

/// Captions placed at the top to clear a low subject keep their preset, so an
/// agent can still list them and correct their words.
#[tokio::test(flavor = "multi_thread")]
async fn captions_placed_above_a_low_subject_stay_preset_captions() {
    use kinewright_core::{
        AssetTranscript, CaptionPreset, ClipContent, Title, TitlePosition, TranscriptWord,
    };

    // A transcript is tied to its file by hash, so the bytes need not decode.
    let source = GeneratedMedia::from_bytes("caption-source", "mp4", b"caption source");
    let mut document = edit_plan_document();
    document.media_pool[0].path = source.path().to_path_buf();
    let asset = &document.media_pool[0];
    let word = |text: &str, start, end| TranscriptWord {
        text: text.into(),
        source_start: TimeCode(start),
        source_end: TimeCode(end),
        speaker: None,
    };
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    media
        .register_transcript(
            asset,
            AssetTranscript {
                asset: asset.id,
                content_sha256: kinewright_media::sha256_file(&asset.path).unwrap(),
                source_fps: asset.fps,
                words: vec![word("Hello", 5, 15), word("there", 16, 30)],
            },
        )
        .unwrap();
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let added = invoke_capability(
        &client,
        "add_styled_captions",
        json!({"expected_revision": 0, "preset": "social", "subject_y_percent": 75}),
    )
    .await;
    assert_eq!(added.is_error, Some(false), "{added:?}");

    let listed = invoke_capability(&client, "get_captions", json!({})).await;
    let listed = listed.structured_content.unwrap();
    assert_eq!(listed["total"], 1, "{listed}");
    let caption = &listed["captions"][0];
    assert_eq!(caption["text"], "Hello there");
    assert_eq!(caption["preset"], "social");
    let clip = ClipId(caption["clip_id"].as_u64().unwrap());
    let social_at_top = |text: &str| {
        ClipContent::Title(Title {
            position: TitlePosition::Top,
            ..CaptionPreset::Social.title(text)
        })
    };
    assert_eq!(
        query_document(&core).clip(clip).unwrap().content,
        social_at_top("Hello there")
    );

    let corrected = invoke_capability(
        &client,
        "plan_caption_corrections",
        json!({
            "expected_revision": 1,
            "corrections": [{"clip_id": clip, "text": "Hello, there."}]
        }),
    )
    .await;
    assert_eq!(corrected.is_error, Some(false), "{corrected:?}");
    au5_commit_prepared(&client, &corrected.structured_content.unwrap()).await;
    assert_eq!(
        query_document(&core).clip(clip).unwrap().content,
        social_at_top("Hello, there.")
    );

    client.cancel().await.unwrap();
    server.shutdown();
}

#[path = "mcp_server/review_range.rs"]
mod review_range;

#[path = "mcp_server/tracked_graphics.rs"]
mod tracked_graphics;

#[path = "mcp_server/angle_cuts.rs"]
mod angle_cuts;
#[path = "mcp_server/continuity.rs"]
mod continuity;
#[path = "mcp_server/cut_neighborhoods.rs"]
mod cut_neighborhoods;
#[path = "mcp_server/paste_clips.rs"]
mod paste_clips;
#[path = "mcp_server/project_decisions.rs"]
mod project_decisions;
#[path = "mcp_server/script_takes.rs"]
mod script_takes;

#[path = "mcp_server/models.rs"]
mod models;
#[path = "mcp_server/particles.rs"]
mod particles;
#[path = "mcp_server/shapes.rs"]
mod shapes;
#[path = "mcp_server/speed_ramps.rs"]
mod speed_ramps;
#[path = "mcp_server/track_mattes.rs"]
mod track_mattes;

#[path = "mcp_server/layer_parenting.rs"]
mod layer_parenting;
#[path = "mcp_server/mask_windows.rs"]
mod mask_windows;
#[path = "mcp_server/picture_effects.rs"]
mod picture_effects;

#[path = "mcp_server/project_format.rs"]
mod project_format;

#[path = "mcp_server/transparent_export.rs"]
mod transparent_export;
