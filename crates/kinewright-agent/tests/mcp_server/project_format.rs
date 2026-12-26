use super::{
    Arc, Command, Core, Document, Effect, FfmpegMediaEngine, McpServer, ParamValue,
    StreamableHttpClientTransport, TimeCode, commit_request, invoke_capability, json,
    mo2_solo_clip, mo2_solo_solid, mo2_solo_stack, mo3_commit, mo3_open_shot, prepare_plan,
    query_document,
};
use kinewright_core::{
    AssetId, ClipContent, ClipId, CompositeId, EffectId, MediaAsset, MediaKind,
    MediaSourceFingerprint, Rational,
};
use rmcp::ServiceExt as _;

fn two_cards() -> Document {
    mo2_solo_stack(
        Document {
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![
            mo2_solo_solid(1, [200, 20, 20], 12),
            mo2_solo_solid(2, [20, 200, 20], 12),
        ],
    )
}

/// Read the format, change the size with a shot in it, meet the refusal of a
/// new rate, and undo, over the real server.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_reads_and_changes_the_project_format() {
    let original = two_cards();
    let (width, height) = original.resolution;
    let fps = original.fps;
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let confirmations = server.confirmations();
    let state = async || {
        let state = invoke_capability(&client, "get_timeline_state", json!({})).await;
        state.content[0].as_text().unwrap().text.clone()
    };
    let format = |size: (u32, u32), rate: u32| {
        json!([{
            "op": "set_project_format",
            "resolution": [size.0, size.1],
            "fps": {"numerator": rate, "denominator": fps.denominator()},
        }])
    };
    mo3_commit(
        &client,
        0,
        json!([{"op": "make_composite", "composite": 1, "name": "card", "clips": [2]}]),
    )
    .await;
    let before = query_document(&core);
    assert!(state().await.contains(&format!("size={width}x{height}")));

    let size = (90, 160);
    let hide = json!([{"op": "set_clip_enabled", "clip": 1, "enabled": false}]);
    let alone = format(size, fps.numerator());
    let after_another = [
        hide.as_array().unwrap().clone(),
        alone.as_array().unwrap().clone(),
    ];
    for operations in [alone, json!(after_another.concat())] {
        let prepared = prepare_plan(&client, 1, operations).await;
        let prepared = prepared.structured_content.unwrap();
        let change = &prepared["preview"]["size_change"];
        assert_eq!(
            change["resized_composites"],
            json!({"total": 1, "listed": [1]}),
            "{prepared}"
        );
    }
    // The person is asked, and nothing changes when they say no.
    let ask = format!(
        "changes the project from {width}x{height} at {fps} fps to 90x160 at {fps} fps",
        fps = fps.numerator()
    );
    let prepared = prepare_plan(&client, 1, format(size, fps.numerator())).await;
    let shown = prepared.structured_content.as_ref().unwrap();
    assert_eq!(
        shown["preview"]["destructive_operations"],
        json!(["set_project_format"])
    );
    let (refused, ()) = tokio::join!(
        client.call_tool(commit_request(1, &prepared)),
        answer(&confirmations, &ask, false),
    );
    assert_eq!(refused.unwrap().is_error, Some(true));
    assert_eq!(query_document(&core), before);
    tokio::join!(
        mo3_commit(&client, 1, format(size, fps.numerator())),
        answer(&confirmations, &ask, true),
    );
    let after = query_document(&core);
    assert_eq!(after.resolution, size);
    assert_eq!(after.composite(CompositeId(1)).unwrap().resolution, size);
    assert!(state().await.contains("size=90x160"));
    let (_, pixel) = mo3_open_shot(&client, json!({"composite": 1, "timecode": 3})).await;
    assert!(pixel.is_some(), "the shot is drawn in the new size");

    for (operations, reason) in [
        (format(size, fps.numerator() + 1), "clips on the timeline"),
        (format((91, 160), fps.numerator()), "even number"),
    ] {
        let prepared = prepare_plan(&client, 2, operations).await;
        let answer = if prepared.is_error == Some(true) {
            prepared
        } else {
            let commit = commit_request(2, &prepared);
            client.call_tool(commit).await.unwrap()
        };
        assert_eq!(answer.is_error, Some(true));
        let text = &answer.content[0].as_text().unwrap().text;
        assert!(text.contains(reason), "{text}");
        assert_eq!(query_document(&core), after);
    }

    let _ = core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), before);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// A new size and the old one again in one plan: asked, because the clips do
/// not come back with the size.
#[tokio::test(flavor = "multi_thread")]
async fn a_new_size_and_back_in_one_plan_is_asked_too() {
    let original = two_cards();
    let ((width, height), fps) = (original.resolution, original.fps);
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let confirmations = server.confirmations();
    mo3_commit(
        &client,
        0,
        json!([{"op": "make_composite", "composite": 1, "name": "card", "clips": [2]}]),
    )
    .await;
    let before = query_document(&core);
    let size = |width: u32, height: u32| {
        json!({
            "op": "set_project_format",
            "resolution": [width, height],
            "fps": {"numerator": fps.numerator(), "denominator": fps.denominator()},
        })
    };
    let prepared = prepare_plan(&client, 1, json!([size(90, 160), size(width, height)])).await;
    let shown = prepared.structured_content.as_ref().unwrap();
    assert_eq!(
        shown["preview"]["size_change"]["resized_composites"],
        json!({"total": 1, "listed": [1]})
    );
    let ask = format!(
        "changes the project from {width}x{height} at {fps} fps to 90x160 at {fps} fps and back",
        fps = fps.numerator()
    );
    let (refused, ()) = tokio::join!(
        client.call_tool(commit_request(1, &prepared)),
        answer(&confirmations, &ask, false),
    );
    assert_eq!(refused.unwrap().is_error, Some(true));
    assert_eq!(query_document(&core), before);
    client.cancel().await.unwrap();
    server.shutdown();
}

/// Wait for the question, check that it says `sentence`, and answer it.
async fn answer(broker: &kinewright_agent::ConfirmationBroker, sentence: &str, yes: bool) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if let Some(request) = broker.pending_requests().into_iter().next() {
            assert!(
                request.description.contains(sentence),
                "{}",
                request.description
            );
            assert!(if yes {
                broker.approve(request.id)
            } else {
                broker.reject(request.id, "keep it")
            });
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "nobody asked");
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
}

fn effect(name: &str, parameters: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(1),
        name: name.to_owned(),
        parameters: (parameters.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

/// Masked footage and a placed colour, resized with their shapes kept.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_is_told_what_a_new_size_crops_moves_and_leaves_to_check() {
    let mut footage = mo2_solo_clip(1, ClipContent::Media, 12);
    footage.asset = AssetId(1);
    footage.effects = vec![effect("mask", &[("center_x_percent", 70)])];
    let mut colour = mo2_solo_solid(2, [20, 200, 20], 12);
    colour.effects = vec![effect("transform", &[("x_percent", 25)])];
    let original = mo2_solo_stack(
        Document {
            duration: TimeCode(12),
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            media_pool: vec![MediaAsset {
                remote_locator: None,
                id: AssetId(1),
                path: "/media/1.mov".into(),
                name: "1.mov".to_owned(),
                duration: TimeCode(90),
                fps: Rational::new(30, 1).unwrap(),
                kind: MediaKind::Video,
                resolution: Some((160, 90)),
                source_fingerprint: MediaSourceFingerprint::unknown(),
                color_description: kinewright_core::ColorDescription::default(),
                hdr_source_metadata: Vec::new(),
                assumed_from: None,
            }],
            ..Document::default()
        },
        vec![footage, colour],
    );
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let confirmations = server.confirmations();
    let operation = json!({
        "op": "set_project_format",
        "resolution": [90, 160],
        "fps": {"numerator": 30, "denominator": 1},
        "keep_shapes": true,
    });
    let prepared = prepare_plan(&client, 0, json!([operation])).await;
    let prepared = prepared.structured_content.unwrap();
    assert_eq!(
        prepared["preview"]["size_change"],
        json!({
            "cropped_or_fitted_clips": {"total": 1, "listed": [1]},
            "moved_layers": {"total": 1, "listed": [{
                "clip": 2,
                "position": [[40, 0], [23, 0]],
                "size": [[160, 90], [90, 160]],
                "moves": false,
            }]},
            "to_check": {"total": 1, "listed": [{"clip": 1, "check": "mask"}]},
            "titles_laid_out_again": 0,
            "resized_composites": {"total": 0, "listed": []},
            "kept_composites": {"total": 0, "listed": []},
        })
    );

    tokio::join!(
        mo3_commit(&client, 0, json!([operation])),
        answer(&confirmations, "from 160x90 at 30 fps to 90x160", true),
    );
    let after = query_document(&core);
    let crop = after.clip(ClipId(1)).unwrap().effects.last().unwrap();
    assert_eq!(crop.name, "reframe");
    client.cancel().await.unwrap();
    server.shutdown();
}
