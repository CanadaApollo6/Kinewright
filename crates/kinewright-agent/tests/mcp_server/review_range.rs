//! Inspect decoded MCP bytes, independently of the renderer and manifest.
use super::{
    Analysis, Arc, AssetId, BASE64, CallToolResult, ClipId, Core, FfmpegMediaEngine,
    GeneratedMedia, MANAGED_BT709_ENCODE_ARGUMENTS, McpServer, Playback,
    StreamableHttpClientTransport, TimeCode, TrackId, TrackKind, cc7_revision, commit_request,
    invoke_capability, json, prepare_plan, query_document, single_clip_document,
};
use base64::Engine as _;
use kinewright_core::{CompositeId, Operation};
use kinewright_media::test_support::ffmpeg_executable;
use rmcp::ServiceExt as _;
use rmcp::model::ResourceContents;

fn fixture() -> GeneratedMedia {
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        "color=black:s=160x90:r=24:d=3,drawbox=color=white:t=fill:enable='gte(t,1.5)'",
        "-f",
        "lavfi",
        "-i",
        "sine=frequency=660:duration=0.20:sample_rate=48000,adelay=1250,apad=whole_dur=3",
    ];
    args.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    args.extend(["-c:a", "aac", "-t", "3"]);
    GeneratedMedia::ffmpeg("review-order", &args, "mp4")
}

fn decode(media: &GeneratedMedia, options: &[&str]) -> Vec<u8> {
    let output = std::process::Command::new(ffmpeg_executable())
        .args(["-nostdin", "-v", "error", "-threads", "1", "-i"])
        .arg(media.path())
        .args(options)
        .arg("pipe:1")
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn assert_success(reply: &CallToolResult) {
    assert_eq!(
        reply.is_error,
        Some(false),
        "{:?}",
        reply.content[0].as_text()
    );
}

fn cues(reply: &CallToolResult) -> (usize, usize) {
    assert_success(reply);
    let resource = reply.content[1].as_resource().unwrap();
    let ResourceContents::BlobResourceContents {
        blob, mime_type, ..
    } = &resource.resource
    else {
        panic!("missing video")
    };
    assert_eq!(mime_type.as_deref(), Some("video/mp4"));
    let media = GeneratedMedia::from_bytes("review-received", "mp4", &BASE64.decode(blob).unwrap());
    let luma = decode(
        &media,
        &[
            "-an",
            "-vf",
            "scale=2:2",
            "-pix_fmt",
            "gray",
            "-f",
            "rawvideo",
        ],
    );
    assert_eq!(luma.len(), 48 * 4);
    let flash = luma
        .as_chunks::<4>()
        .0
        .iter()
        .position(|frame| frame[0] > 160)
        .unwrap();
    let pcm = decode(&media, &["-vn", "-ar", "48000", "-ac", "1", "-f", "f32le"]);
    let tone = pcm
        .as_chunks::<4>()
        .0
        .iter()
        .position(|s| f32::from_le_bytes(*s).abs() > 0.03)
        .unwrap();
    (flash, tone)
}

fn request() -> serde_json::Value {
    json!({"expected_revision":0,"range":{"start":15,"end":57},"handle_frames":3,"format":"mp4"})
}

#[tokio::test(flavor = "multi_thread")]
async fn audition_moves_sound_across_a_picture_cue_without_touching_the_cut() {
    let input = fixture();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut asset = media.probe(input.path()).unwrap();
    asset.id = AssetId(42);
    let mut doc = single_clip_document(asset);
    let mut sound = doc.tracks[0].clone();
    sound.kind = TrackKind::Audio;
    sound.id = TrackId(2);
    sound.clips[0].id = ClipId(2);
    doc.tracks[0].clips[0].picture_only = true;
    doc.tracks.push(sound);
    let core = Core::for_test(doc.clone()).unwrap();
    let position = media.position();
    let server = McpServer::start(core.clone(), media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let before = invoke_capability(&client, "get_review_range", request()).await;
    let (flash, tone) = cues(&before);
    // The picture changes one second into the interval. Sound leads by 250 ms.
    assert_eq!(flash, 24);
    assert!(tone.abs_diff(36_000) < 128, "tone at {tone}");
    let plan = prepare_plan(
        &client,
        0,
        json!([
            {"op":"trim_clip","clip":2,"new_source":{"start":0,"end":60}},
            {"op":"move_clip","clip":2,"to_track":2,"to":12}
        ]),
    )
    .await;
    assert_success(&plan);
    let id = plan.structured_content.as_ref().unwrap()["plan_id"].clone();
    let mut args = request();
    args["plan_id"] = id;
    let after = invoke_capability(&client, "get_review_range", args.clone()).await;
    let (same_flash, later) = cues(&after);
    assert_eq!(same_flash, flash);
    assert!(later.abs_diff(60_000) < 128, "shifted tone at {later}");
    let manifest = &after.structured_content.as_ref().unwrap();
    assert_eq!(manifest["target"], "prepared_plan");
    assert_eq!(manifest["covered"], json!({"start":12,"end":60}));
    assert_eq!(manifest["audio"]["sample_frames"], 96000);
    assert_eq!(manifest["model_receipt"], "unconfirmed");
    assert_eq!(manifest["landmarks"][0]["layers"][0]["source_frame"], 12);
    assert_eq!(query_document(&core), doc);
    assert_eq!(media.position(), position);
    assert_eq!(cc7_revision(&client).await, 0);
    let commit = client.call_tool(commit_request(0, &plan)).await.unwrap();
    assert_success(&commit);
    assert_eq!(cc7_revision(&client).await, 1);
    assert_eq!(
        query_document(&core).tracks[1].clips[0].timeline_start,
        TimeCode(12)
    );
    assert_eq!(query_document(&core).duration, doc.duration);
    let mut committed = request();
    committed["expected_revision"] = json!(1);
    let replay = invoke_capability(&client, "get_review_range", committed).await;
    assert_eq!(cues(&replay), (same_flash, later));
    let stale = invoke_capability(&client, "get_review_range", args).await;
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
}

#[tokio::test(flavor = "multi_thread")]
async fn nested_picture_and_source_review_keep_their_own_clocks() {
    let input = fixture();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut asset = media.probe(input.path()).unwrap();
    asset.id = AssetId(42);
    let mut doc = single_clip_document(asset);
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "shot".into(),
        clips: vec![ClipId(1)],
    }
    .apply(&mut doc)
    .unwrap();
    let core = Core::for_test(doc).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let shot = invoke_capability(&client, "get_review_range", request()).await;
    let (flash, sound) = cues(&shot);
    assert_eq!(flash, 24);
    assert!(sound.abs_diff(36_000) < 128);
    let layer = &shot.structured_content.unwrap()["landmarks"][0]["layers"][0];
    assert_eq!(layer["shot_id"], 1);
    assert_eq!(layer["layers"][0]["asset_id"], 42);
    assert_eq!(layer["layers"][0]["source_frame"], 12);
    let mut args = request();
    args["format"] = json!("frames_and_audio");
    args["range"]["start"] = json!(1);
    args["asset_id"] = json!(42);
    let source = invoke_capability(&client, "get_review_range", args.clone()).await;
    assert_success(&source);
    let manifest = source.structured_content.unwrap();
    assert_eq!(manifest["covered"], json!({"start":0,"end":60}));
    assert_eq!(manifest["landmarks"][0]["source_frame"], 0);
    assert_eq!(manifest["landmarks"][11]["source_frame"], 59);
    let levels = manifest["audio"]["frame_peak_dbfs"].as_array().unwrap();
    assert_eq!(levels.len(), 60);
    assert_eq!(
        levels.iter().position(|d| d.as_i64().unwrap() > -30),
        Some(30)
    );
    assert_eq!(source.content[1].as_image().unwrap().mime_type, "image/png");
    let audio = source.content[2].as_audio().unwrap();
    assert_eq!(audio.mime_type, "audio/wav");
    let wav = BASE64.decode(&audio.data).unwrap();
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(wav.len(), 44 + 120_000 * 4);
    assert_eq!(&wav[20..24], &[1, 0, 2, 0]); // PCM, stereo
    let onset = wav[44..]
        .as_chunks::<4>()
        .0
        .iter()
        .position(|pair| i16::from_le_bytes([pair[0], pair[1]]).unsigned_abs() > 980)
        .unwrap();
    assert!(onset.abs_diff(60_000) < 128, "source sound at {onset}");
    for extra in [
        json!({"plan_id":1}),
        json!({"asset_id":999}),
        json!({"range":{"start":2,"end":2}}),
        json!({"range":{"start":-1,"end":4}}),
    ] {
        let mut invalid = args.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let refused = invoke_capability(&client, "get_review_range", invalid).await;
        assert_eq!(refused.is_error, Some(true));
        assert_eq!(refused.content.len(), 1);
    }
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn codex_gets_one_inline_manifest_and_actual_picture_and_sound() {
    let input = fixture();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut asset = media.probe(input.path()).unwrap();
    asset.id = AssetId(42);
    let core = Core::for_test(single_clip_document(asset)).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let mut info = rmcp::model::ClientInfo::default();
    info.client_info.name = "codex-mcp-client".into();
    let client = info
        .serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
        .await
        .unwrap();
    let result = client
        .call_tool(
            rmcp::model::CallToolRequestParams::new("invoke_capability").with_arguments(
                json!({"name":"get_review_range","arguments": request()})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_success(&result);
    assert!(result.structured_content.is_none());
    assert_eq!(result.content.len(), 3);
    let text = &result.content[0].as_text().unwrap().text;
    let manifest: serde_json::Value =
        serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap();
    assert_eq!(manifest["requested_format"], "mp4");
    assert_eq!(manifest["format"], "frames_and_audio");
    assert_eq!(manifest["landmarks"][1]["program_frame"], 15);
    let peaks = manifest["audio"]["frame_peak_dbfs"].as_array().unwrap();
    assert_eq!(peaks.len(), 48);
    assert_eq!(
        peaks.iter().position(|v| v.as_i64().unwrap() > -30),
        Some(18)
    );
    assert_eq!(result.content[1].as_image().unwrap().mime_type, "image/png");
    assert_eq!(result.content[2].as_audio().unwrap().mime_type, "audio/wav");
    client.cancel().await.unwrap();
    server.shutdown();
}
