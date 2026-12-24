//! Inspect decoded MCP bytes, independently of the renderer and manifest.
use super::{
    Analysis, Arc, AssetId, BASE64, CallToolResult, ClipId, Core, FfmpegMediaEngine,
    GeneratedMedia, MANAGED_BT709_ENCODE_ARGUMENTS, McpServer, Playback,
    StreamableHttpClientTransport, TimeCode, TrackId, TrackKind, cc7_revision, commit_request,
    invoke_capability, json, prepare_plan, query_document, single_clip_document,
};
use base64::Engine as _;
use kinewright_core::{AssetTranscript, CompositeId, MediaAsset, Operation, TranscriptWord};
use kinewright_media::test_support::ffmpeg_executable;
use rmcp::ServiceExt as _;
use rmcp::model::ResourceContents;

fn fixture() -> GeneratedMedia {
    fixture_at("24")
}

fn fixture_at(rate: &str) -> GeneratedMedia {
    let video =
        format!("color=black:s=160x90:r={rate}:d=3,drawbox=color=white:t=fill:enable='gte(t,1.5)'");
    cue_fixture(&video)
}

fn cue_fixture(video: &str) -> GeneratedMedia {
    let mut args = vec![
        "-f",
        "lavfi",
        "-i",
        video,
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

fn register_words(
    media: &kinewright_media::SessionMedia,
    asset: &MediaAsset,
    words: Vec<TranscriptWord>,
) {
    media
        .register_transcript(
            asset,
            AssetTranscript {
                asset: asset.id,
                content_sha256: kinewright_media::sha256_file(&asset.path).unwrap(),
                source_fps: asset.fps,
                words,
            },
        )
        .unwrap();
}

fn mark_tone(media: &kinewright_media::SessionMedia, asset: &MediaAsset) {
    register_words(
        media,
        asset,
        vec![TranscriptWord {
            text: "cue".into(),
            source_start: TimeCode(30),
            source_end: TimeCode(35),
            speaker: None,
        }],
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn fractional_review_keeps_the_earliest_words_across_tracks() {
    let input = fixture_at("30000/1001");
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut asset = media.probe(input.path()).unwrap();
    asset.id = AssetId(42);
    register_words(
        &media,
        &asset,
        (0..82)
            .map(|frame| TranscriptWord {
                text: frame.to_string(),
                source_start: TimeCode(frame),
                source_end: TimeCode(frame + 1),
                speaker: None,
            })
            .collect(),
    );
    let mut doc = single_clip_document(asset);
    let mut lead = doc.tracks[0].clone();
    lead.kind = TrackKind::Audio;
    lead.id = TrackId(2);
    lead.clips[0].id = ClipId(2);
    lead.clips[0].source_range = TimeCode(80)..TimeCode(82);
    doc.tracks.push(lead);
    doc.tracks[0].clips[0].timeline_start = TimeCode(2);
    doc.tracks[0].clips[0].source_range.end = TimeCode(70);
    doc.duration = TimeCode(72);
    let core = Core::for_test(doc).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let args =
        json!({"expected_revision":0,"range":{"start":1,"end":69},"format":"frames_and_audio"});
    let reply = invoke_capability(&client, "get_review_range", args).await;
    assert_success(&reply);
    let manifest = reply.structured_content.unwrap();
    let cached = &manifest["cached_words"];
    assert_eq!(cached["truncated"], true);
    let words = cached["words"].as_array().unwrap();
    assert_eq!(words.len(), 64);
    assert_eq!(words[0]["text"], "81");
    assert_eq!(words[0]["start"], 1);
    assert_eq!(words[0]["end"], 2);
    assert_eq!(
        words[0]["project_samples"],
        json!({"start":1601,"end":3203})
    );
    assert_eq!(words[1]["text"], "0");
    assert_eq!(words[1]["start"], 2);
    assert_eq!(words[1]["project_samples"]["start"], 3_203);
    assert_eq!(words[63]["text"], "62");

    let source = invoke_capability(
        &client,
        "get_review_range",
        json!({"expected_revision":0,"asset_id":42,"range":{"start":0,"end":67},"format":"frames_and_audio"}),
    )
    .await;
    assert_success(&source);
    let program_wav = BASE64
        .decode(&reply.content[2].as_audio().unwrap().data)
        .unwrap();
    let source_wav = BASE64
        .decode(&source.content[2].as_audio().unwrap().data)
        .unwrap();
    let lead_samples = 3_203 - 1_601;
    let program_pcm = &program_wav[44 + lead_samples * 4..];
    let source_pcm = &source_wav[44..];
    assert!(source_pcm.iter().any(|&byte| byte != 0));
    assert_eq!(program_pcm.len(), source_pcm.len());
    let first_mismatch = program_pcm
        .as_chunks::<4>()
        .0
        .iter()
        .zip(source_pcm.as_chunks::<4>().0)
        .position(|(actual, expected)| actual != expected);
    assert_eq!(first_mismatch, None, "first differing stereo sample");
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn audition_places_an_imported_hit_on_the_picture_change_before_commit() {
    let input = fixture();
    let file = GeneratedMedia::ffmpeg(
        "review-hit",
        &[
            "-i",
            input.path().to_str().unwrap(),
            "-vn",
            "-c:a",
            "pcm_s16le",
        ],
        "wav",
    );
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut picture = media.probe(input.path()).unwrap();
    picture.id = AssetId(42);
    let mut doc = single_clip_document(picture);
    doc.tracks[0].clips[0].picture_only = true;
    let mut sound = media.probe(file.path()).unwrap();
    sound.id = AssetId(43);
    doc.media_pool.push(sound);
    let core = Core::for_test(doc.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let plan = invoke_capability(
        &client,
        "plan_sound_cue",
        json!({"expected_revision":0, "asset_id":43, "target":{"frame":36},
               "impact_sample":60_000, "gain_tenth_db":0}),
    )
    .await;
    assert_success(&plan);
    let result = plan.structured_content.unwrap();
    assert_eq!(result["alignment_error_samples"], 0);
    assert_eq!(result["placement"]["at"], 6);
    let mut args = request();
    args["plan_id"] = result["prepared_edit_plan"]["plan_id"].clone();
    let audition = invoke_capability(&client, "get_review_range", args).await;
    let (flash, hit) = cues(&audition);
    assert_eq!(flash, 24);
    assert!(hit.abs_diff(flash * 2_000) < 128, "hit at sample {hit}");
    assert_eq!(query_document(&core), doc);
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn audition_moves_sound_across_a_picture_cue_without_touching_the_cut() {
    let input = fixture();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut asset = media.probe(input.path()).unwrap();
    asset.id = AssetId(42);
    mark_tone(&media, &asset);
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
    let initial = before.structured_content.as_ref().unwrap();
    assert_eq!(initial["cached_words"]["words"][0]["start"], 30);
    assert_eq!(initial["audio"]["inputs"][0]["clip_path"], json!([2]));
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
    assert_eq!(manifest["audio"]["sample_frames"], 96_000);
    let inputs = manifest["audio"]["inputs"].as_array().unwrap();
    assert_eq!(inputs.len(), 1);
    assert_eq!(inputs[0]["clip_path"], json!([2]));
    assert_eq!(inputs[0]["source_samples"], json!({"start":0,"end":96_000}));
    assert_eq!(
        inputs[0]["project_samples"],
        json!({"start":24_000,"end":120_000})
    );
    let words = &manifest["cached_words"]["words"];
    assert_eq!(words.as_array().unwrap().len(), 1);
    assert_eq!(words[0]["clip_id"], 2);
    assert_eq!(words[0]["start"], 42);
    assert_eq!(words[0]["end"], 47);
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
    assert_eq!(
        replay.structured_content.unwrap()["cached_words"]["words"],
        *words
    );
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
    mark_tone(&media, &asset);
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
    let program = shot.structured_content.unwrap();
    let layer = &program["landmarks"][0]["layers"][0];
    assert_eq!(layer["shot_id"], 1);
    assert_eq!(layer["layers"][0]["asset_id"], 42);
    assert_eq!(layer["layers"][0]["source_frame"], 12);
    let words = &program["cached_words"]["words"];
    assert_eq!(words.as_array().unwrap().len(), 1);
    assert_eq!(words[0]["text"], "cue");
    assert_eq!(words[0]["start"], 30);
    assert_eq!(words[0]["end"], 35);
    assert_eq!(words[0]["clip_path"], json!([layer["clip_id"], 1]));
    let mut args = request();
    args["format"] = json!("frames_and_audio");
    args["range"]["start"] = json!(1);
    args["asset_id"] = json!(42);
    let source = invoke_capability(&client, "get_review_range", args.clone()).await;
    assert_success(&source);
    let manifest = source.structured_content.unwrap();
    assert_eq!(manifest["covered"], json!({"start":0,"end":60}));
    assert_eq!(manifest["cached_words"]["scope"], "asset");
    assert_eq!(manifest["audio"]["inputs"][0]["clip_path"], json!(null));
    assert_eq!(manifest["cached_words"]["words"][0]["start"], 30);
    assert_eq!(manifest["cached_words"]["words"][0]["clip_id"], json!(null));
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
async fn repeated_trimmed_shots_follow_the_mix_through_a_proposed_mute() {
    let input = fixture();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut asset = media.probe(input.path()).unwrap();
    asset.id = AssetId(42);
    mark_tone(&media, &asset);
    let mut doc = single_clip_document(asset);
    for id in [1, 2] {
        Operation::MakeComposite {
            composite: CompositeId(id),
            name: format!("shot {id}"),
            clips: vec![doc.tracks[0].clips[0].id],
        }
        .apply(&mut doc)
        .unwrap();
        doc.tracks[0].clips[0].source_range = TimeCode(12)..doc.duration;
        doc.duration.0 -= 12;
    }
    let first = &mut doc.tracks[0].clips[0];
    first.source_range.end = TimeCode(48);
    let mut second = first.clone();
    second.id = ClipId(99);
    second.timeline_start = TimeCode(36);
    second.source_range = TimeCode(20)..TimeCode(56);
    doc.tracks[0].clips.push(second);
    doc.duration = TimeCode(72);
    let core = Core::for_test(doc.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let mut args =
        json!({"expected_revision":0,"range":{"start":0,"end":72},"format":"frames_and_audio"});
    let reply = invoke_capability(&client, "get_review_range", args.clone()).await;
    assert_success(&reply);
    let manifest = reply.structured_content.unwrap();
    let words = manifest["cached_words"]["words"].as_array().unwrap();
    assert_eq!(words.len(), 2);
    let peaks = manifest["audio"]["frame_peak_dbfs"].as_array().unwrap();
    for (i, start, end, source) in [(0, 6, 11, 60_000), (1, 36, 39, 64_000)] {
        let word = &words[i];
        assert_eq!(word["start"], start);
        assert_eq!(word["end"], end);
        assert_eq!(word["partial"], i == 1);
        assert_eq!(word["clip_id"], 1);
        assert_eq!(word["source_word_frames"], json!({"start":30,"end":35}));
        assert_eq!(word["source_samples"], json!({"start":source,"end":70_000}));
        assert_eq!(word["clip_path"][0], json!(doc.tracks[0].clips[i].id));
        assert_eq!(word["clip_path"].as_array().unwrap().len(), 3);
        let routed =
            &manifest["audio"]["inputs"][usize::try_from(word["input"].as_u64().unwrap()).unwrap()];
        assert_eq!(routed["clip_path"], word["clip_path"]);
        assert_eq!(routed["transcript"], "ready");
        assert_eq!(
            routed["source_fps"],
            json!({"numerator":24,"denominator":1})
        );
        assert!(peaks[start].as_i64().unwrap() > -30);
        assert!(peaks[start - 1].as_i64().unwrap() < -30);
    }
    let plan = prepare_plan(
        &client,
        0,
        json!([{"op":"set_track_mix","track":1,"gain_tenth_db":0,"pan_percent":0,"mute":true,"solo":false}]),
    ).await;
    assert_success(&plan);
    args["plan_id"] = plan.structured_content.unwrap()["plan_id"].clone();
    let muted = invoke_capability(&client, "get_review_range", args).await;
    assert_success(&muted);
    let manifest = muted.structured_content.unwrap();
    assert_eq!(manifest["audio"]["inputs"], json!([]));
    assert_eq!(manifest["cached_words"]["words"], json!([]));
    assert!(
        manifest["audio"]["frame_peak_dbfs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|peak| peak == -120)
    );
    assert_eq!(query_document(&core), doc);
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
    let result = invoke_capability(&client, "get_review_range", request()).await;
    assert_success(&result);
    assert!(result.structured_content.is_none());
    assert_eq!(result.content.len(), 3);
    let text = &result.content[0].as_text().unwrap().text;
    let manifest: serde_json::Value =
        serde_json::from_str(&text[text.find('{').unwrap()..]).unwrap();
    assert_eq!(manifest["requested_format"], "mp4");
    assert_eq!(manifest["format"], "frames_and_audio");
    assert_eq!(manifest["landmarks"][1]["program_frame"], 15);
    assert_eq!(
        manifest["audio"]["inputs"][0]["transcript"],
        "not_requested"
    );
    assert_eq!(manifest["cached_words"]["words"], json!([]));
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

fn frame_is_white(image: &rmcp::model::ContentBlock, mime: &str) -> bool {
    let block = image.as_image().unwrap();
    assert_eq!(block.mime_type, mime);
    let decoded = image::load_from_memory(&BASE64.decode(&block.data).unwrap())
        .unwrap()
        .into_luma8();
    assert_eq!(decoded.dimensions(), (160, 90));
    decoded.get_pixel(80, 45).0[0] > 160
}

#[tokio::test(flavor = "multi_thread")]
async fn motion_keeps_a_one_frame_flash_and_labels_fractional_wav_boundaries_on_codex() {
    let input = cue_fixture(
        "color=black:s=160x90:r=30000/1001:d=3,drawbox=color=white:t=fill:enable='eq(n,17)'",
    );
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
    let args = json!({"expected_revision":0,"range":{"start":1,"end":49},"format":"motion"});
    let result = invoke_capability(&client, "get_review_range", args).await;
    assert_success(&result);
    assert!(result.structured_content.is_none());
    assert_eq!(result.content.len(), 100);
    let text = &result.content.last().unwrap().as_text().unwrap().text;
    let manifest: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(manifest["format"], "motion");
    assert_eq!(manifest["resolution"], json!([160, 90]));
    let at = |n: usize| n * 8_008 / 5;
    for frame in 1..49 {
        let offset = at(frame) - at(1);
        assert_eq!(manifest["landmarks"][frame - 1]["wav_sample"], offset);
        assert_eq!(
            result.content[2 * frame - 1].as_text().unwrap().text,
            format!("frame {frame} at WAV sample {offset}")
        );
        assert_eq!(
            frame_is_white(&result.content[2 * frame], "image/jpeg"),
            frame == 17,
            "frame {frame}"
        );
    }
    let wav = BASE64
        .decode(&result.content[98].as_audio().unwrap().data)
        .unwrap();
    assert_eq!(wav.len(), 44 + 4 * (at(49) - at(1)));
    let inspect = json!({"expected_revision":0,"asset_id":42,"range":{"start":17,"end":18},"format":"motion"});
    let detail = invoke_capability(&client, "get_review_range", inspect).await;
    assert_success(&detail);
    assert_eq!(detail.content.len(), 6);
    assert!(frame_is_white(&detail.content[2], "image/png"));
    client.cancel().await.unwrap();
    let mut claude = rmcp::model::ClientInfo::default();
    claude.client_info.name = "claude-code".into();
    let client = claude
        .serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
        .await
        .unwrap();
    let review = invoke_capability(
        &client,
        "get_review_range",
        json!({"expected_revision":0,"range":{"start":16,"end":18},"format":"motion"}),
    )
    .await;
    assert_success(&review);
    assert!(review.structured_content.is_none());
    assert_eq!(
        review.content[3].as_text().unwrap().text,
        "frame 17 at WAV sample 1602"
    );
    assert!(frame_is_white(&review.content[4], "image/jpeg"));
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn compare_motion_uses_common_handles_and_delivers_each_cuts_own_picture_and_sound() {
    let input = fixture();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut asset = media.probe(input.path()).unwrap();
    asset.id = AssetId(42);
    mark_tone(&media, &asset);
    let doc = single_clip_document(asset);
    let core = Core::for_test(doc.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let position = media.position();
    let plan = prepare_plan(
        &client,
        0,
        json!([
            {"op":"trim_clip","clip":1,"new_source":{"start":4,"end":52}},
            {"op":"move_clip","clip":1,"to_track":1,"to":0}
        ]),
    )
    .await;
    assert_success(&plan);
    let id = &plan.structured_content.as_ref().unwrap()["plan_id"];
    let args = json!({"expected_revision":0,"plan_id":id,"range":{"start":28,"end":46},"handle_frames":4,"format":"compare_motion"});
    for change in [
        json!({"plan_id":null}),
        json!({"asset_id":42}),
        json!({"handle_frames":5}),
        json!({"range":{"start":44,"end":49}}),
        json!({"plan_id":null,"format":"motion","range":{"start":0,"end":45}}),
    ] {
        let mut invalid = args.clone();
        invalid
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        let error = invoke_capability(&client, "get_review_range", invalid).await;
        assert_eq!(error.is_error, Some(true));
        assert_eq!(error.content.len(), 1);
    }
    let review = invoke_capability(&client, "get_review_range", args.clone()).await;
    assert_success(&review);
    assert!(review.structured_content.is_none());
    let text = &review.content.last().unwrap().as_text().unwrap().text;
    let manifest: serde_json::Value = serde_json::from_str(text).unwrap();
    assert_eq!(manifest["covered"], json!({"start":24,"end":48}));
    assert_eq!(manifest["plan_id"], *id);
    assert_eq!(review.content.len(), 102);
    for (label, target, shift, base) in [("A", "program", 0, 1), ("B", "prepared_plan", 4, 51)] {
        let take = &manifest["takes"][label];
        assert_eq!(take["target"], target);
        assert_eq!(take["cached_words"]["words"][0]["start"], 30 - shift);
        for n in 0..24 {
            let frame = 24 + n;
            let index = base + 2 * n;
            assert_eq!(
                review.content[index].as_text().unwrap().text,
                format!("{label} frame {frame} at WAV sample {}", n * 2000)
            );
            assert_eq!(
                frame_is_white(&review.content[index + 1], "image/jpeg"),
                frame + shift >= 36
            );
            assert_eq!(
                take["landmarks"][n]["layers"][0]["source_frame"],
                frame + shift
            );
        }
        let wav = BASE64
            .decode(&review.content[base + 49].as_audio().unwrap().data)
            .unwrap();
        assert_eq!(wav.len(), 44 + 4 * 48_000);
        let tone = tone_start(&wav).unwrap();
        assert!(
            tone.abs_diff((6 - shift) * 2000) < 128,
            "{label} tone at {tone}"
        );
    }
    assert_eq!(query_document(&core), doc);
    assert_eq!(media.position(), position);
    assert_success(&client.call_tool(commit_request(0, &plan)).await.unwrap());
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

fn tone_start(wav: &[u8]) -> Option<usize> {
    wav[44..]
        .as_chunks::<4>()
        .0
        .iter()
        .position(|s| i16::from_le_bytes([s[0], s[1]]).unsigned_abs() > 980)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_j_cut_brings_in_the_next_line_under_the_old_picture_and_keeps_both_links() {
    use kinewright_core::{Command, Event, LinkId};

    let input = fixture();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut asset = media.probe(input.path()).unwrap();
    asset.id = AssetId(42);
    mark_tone(&media, &asset);
    let mut doc = single_clip_document(asset);
    let left = &mut doc.tracks[0].clips[0];
    left.source_range.end = TimeCode(24);
    left.link = Some(LinkId(1));
    let mut right = left.clone();
    right.id = ClipId(2);
    right.link = Some(LinkId(2));
    right.timeline_start = TimeCode(24);
    right.source_range = TimeCode(36)..TimeCode(60);
    doc.tracks[0].clips.push(right);
    let mut audio = doc.tracks[0].clone();
    audio.id = TrackId(2);
    audio.kind = TrackKind::Audio;
    audio.clips[0].id = ClipId(3);
    audio.clips[1].id = ClipId(4);
    for picture in &mut doc.tracks[0].clips {
        picture.picture_only = true;
    }
    doc.tracks.push(audio);
    doc.duration = TimeCode(48);

    let core = Core::for_test(doc.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let plan = prepare_plan(
        &client,
        0,
        json!([{"op":"roll_edit","left_clip":3,"right_clip":4,"to":18}]),
    )
    .await;
    assert_success(&plan);
    let id = &plan.structured_content.as_ref().unwrap()["plan_id"];
    let review = invoke_capability(
        &client,
        "get_review_range",
        json!({
            "expected_revision": 0, "plan_id": id,
            "range": {"start": 16, "end": 28}, "format": "compare_motion"
        }),
    )
    .await;
    assert_success(&review);
    let pictures = review
        .content
        .iter()
        .filter(|c| c.as_image().is_some())
        .collect::<Vec<_>>();
    assert_eq!(pictures.len(), 24);
    for (n, (a, b)) in pictures[..12].iter().zip(&pictures[12..]).enumerate() {
        assert_eq!(frame_is_white(a, "image/jpeg"), 16 + n >= 24);
        assert!(
            a.as_image() == b.as_image(),
            "picture changed at frame {}",
            16 + n
        );
    }
    let starts = review
        .content
        .iter()
        .filter_map(|c| c.as_audio())
        .map(|audio| tone_start(&BASE64.decode(&audio.data).unwrap()))
        .collect::<Vec<_>>();
    assert!(
        matches!(starts.as_slice(), [None, Some(at)] if at.abs_diff(4_000) < 128),
        "tone onsets {starts:?}"
    );
    let manifest: serde_json::Value =
        serde_json::from_str(&review.content.last().unwrap().as_text().unwrap().text).unwrap();
    let takes = &manifest["takes"];
    assert_eq!(takes["A"]["cached_words"]["words"], json!([]));
    assert_eq!(takes["B"]["cached_words"]["words"][0]["start"], 18);
    assert_eq!(query_document(&core), doc);
    assert_success(&client.call_tool(commit_request(0, &plan)).await.unwrap());
    let mut expected = doc.clone();
    expected.tracks[1].clips[0].source_range.end = TimeCode(18);
    expected.tracks[1].clips[1].source_range.start = TimeCode(30);
    expected.tracks[1].clips[1].timeline_start = TimeCode(18);
    assert_eq!(query_document(&core), expected);
    let Event::DocumentChanged { doc: restored, .. } = core.request(Command::Undo).unwrap() else {
        panic!("a single undo should restore both cuts");
    };
    assert_eq!(*restored, doc);
    client.cancel().await.unwrap();
    server.shutdown();
}
