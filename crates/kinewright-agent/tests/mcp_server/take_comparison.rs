//! Two readings of one line: the pause each recording holds, and the pause the cut keeps.

use super::super::{
    Arc, CallToolRequestParams, CallToolResult, Command, Core, Document, FfmpegMediaEngine,
    McpServer, RoleClient, RunningService, StreamableHttpClientTransport, TimeCode,
    au5_commit_prepared, commit_request, invoke_capability, json, prepare_plan, query_document,
    single_clip_document,
};
use super::add_at;
use rmcp::ServiceExt as _;
use serde_json::Value;

const LINE: &str = "He waits, then makes the pass.";

type Client = RunningService<RoleClient, ()>;

fn body(reply: CallToolResult) -> Value {
    assert_eq!(reply.is_error, Some(false), "{:?}", reply.content);
    reply.structured_content.expect("a structured reply")
}

fn assert_stale(reply: &CallToolResult) {
    assert_eq!(reply.is_error, Some(true));
    let text = &reply.content[0].as_text().unwrap().text;
    assert!(text.contains("revision conflict"), "{text}");
}

async fn search(client: &Client, revision: u64) -> CallToolResult {
    let ask = json!({
        "expected_revision": revision, "script": LINE, "format": "plain_text", "asset_ids": [11, 22]
    });
    invoke_capability(client, "get_script_takes", ask).await
}

/// Reviews from the first frame to `end`, which holds one reading of the line.
async fn review(client: &Client, revision: u64, end: &Value, plan: Option<&Value>) -> Value {
    let mut ask = json!({
        "expected_revision": revision, "range": {"start": 0, "end": end},
        "format": "frames_and_audio"
    });
    if let Some(plan) = plan {
        ask["plan_id"] = plan.clone();
    }
    let reply = invoke_capability(client, "get_review_range", ask).await;
    assert!(reply.content.iter().any(|part| part.as_image().is_some()));
    assert!(reply.content.iter().any(|part| part.as_audio().is_some()));
    body(reply)
}

fn samples(range: &Value) -> std::ops::Range<i64> {
    range["start"].as_i64().unwrap()..range["end"].as_i64().unwrap()
}

/// The 48 kHz samples between "waits," and "then" once all six words are whole and in order.
/// Only the take's own pause may fill them, so another clip, a hole or padding fails.
fn kept_pause(review: &Value, take: &Value) -> i64 {
    let cached = &review["cached_words"];
    assert_eq!(cached["truncated"], false);
    let words = cached["words"].as_array().unwrap();
    let heard: Vec<_> = words.iter().map(|w| w["text"].as_str().unwrap()).collect();
    assert_eq!(heard.join(" "), LINE);
    for word in words {
        assert_eq!(word["asset_id"], take["asset_id"]);
        assert_eq!(word["partial"], false, "{word}");
    }
    let spoken = |at: usize| samples(&words[at]["source_word_frames"]);
    assert_eq!(
        json!({"start": spoken(0).start, "end": spoken(5).end}),
        take["word_range"]
    );
    // Asset 11 runs at 24 frames a second, 2,000 samples each.
    let pause = spoken(1).end * 2_000..spoken(2).start * 2_000;
    let placed = |at: usize| samples(&words[at]["project_samples"]);
    let between = placed(1).end..placed(2).start;
    let from_take: i64 = review["audio"]["inputs"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|input| input["asset_id"] == take["asset_id"])
        .map(|input| {
            let (source, project) = (
                samples(&input["source_samples"]),
                samples(&input["project_samples"]),
            );
            let shift = project.start - source.start;
            let start = source.start.max(pause.start).max(between.start - shift);
            let end = source.end.min(pause.end).min(between.end - shift);
            (end - start).max(0)
        })
        .sum();
    assert_eq!(between.end - between.start, from_take, "{review}");
    from_take
}

/// Closes the cut inside the take again, as one edit at revision 1.
async fn restore_pause(client: &Client, cut: &Document) {
    let [before, after] = &cut.tracks[0].clips[..] else {
        panic!("the pause should split the take once: {cut:?}");
    };
    let missing = after.source_range.start.0 - before.source_range.end.0;
    let restore = prepare_plan(
        client,
        1,
        json!([
            {"op": "move_clip", "clip": after.id, "to_track": cut.tracks[0].id,
             "to": after.timeline_start.0 + missing},
            {"op": "trim_clip", "clip": before.id, "new_source": {
                "start": before.source_range.start, "end": after.source_range.start}},
        ]),
    )
    .await;
    assert_eq!(restore.is_error, Some(false), "{restore:?}");
    body(client.call_tool(commit_request(1, &restore)).await.unwrap());
}

/// The named facts of each take of the only line.
fn facts(found: &Value, names: &[&str]) -> Value {
    let takes = found["lines"][0]["takes"].as_array().unwrap();
    let rows = takes.iter().map(|take| {
        let row: Vec<_> = names.iter().map(|name| &take[*name]).collect();
        json!(row)
    });
    rows.collect()
}

/// Calls served tools on an empty project.
async fn ask_registry(calls: Vec<(&'static str, Value)>) -> Vec<Value> {
    let core = Core::for_test(Document::default()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let mut replies = Vec::new();
    for (tool, arguments) in calls {
        let request =
            CallToolRequestParams::new(tool).with_arguments(arguments.as_object().unwrap().clone());
        replies.push(body(client.call_tool(request).await.unwrap()));
    }
    client.cancel().await.unwrap();
    server.shutdown();
    replies
}

#[tokio::test(flavor = "multi_thread")]
async fn the_script_search_is_found_by_comparing_takes_or_their_pause() {
    let queries = ["script takes", "compare takes", "take pause"];
    let calls = queries.map(|query| ("search_capabilities", json!({"query": query})));
    let replies = ask_registry(calls.into()).await;
    let found: Vec<_> = queries
        .iter()
        .zip(&replies)
        .map(|(query, reply)| {
            let names = reply["capabilities"].as_array().unwrap();
            (
                *query,
                names
                    .iter()
                    .any(|found| found["name"] == "get_script_takes"),
            )
        })
        .collect();
    assert_eq!(found, queries.map(|query| (query, true)));
}

#[tokio::test(flavor = "multi_thread")]
async fn continuity_search_finds_the_motion_review_and_its_guide() {
    let replies = ask_registry(vec![
        ("search_capabilities", json!({"query":"cut continuity"})),
        ("get_capability", json!({"name":"get_review_range"})),
    ])
    .await;
    let found = replies[0]["capabilities"].as_array().unwrap();
    assert!(found.iter().any(|hit| hit["name"] == "get_review_range"));
    assert!(found.iter().all(|hit| hit.get("guide").is_none()));
    let guide = replies[1]["guide"].as_str().unwrap();
    for word in [
        "picture_joins",
        "step_back_frames",
        "compare_motion",
        "audio.inputs",
        "project_samples",
        "source_samples",
    ] {
        assert!(guide.contains(word), "{guide}");
    }
    assert!(guide.len() < 2_000);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_script_search_opens_with_a_short_guide_to_reviewing_the_cut() {
    let names = [
        "get_script_takes",
        "get_review_range",
        "plan_dialogue_assembly",
    ];
    let opened = ask_registry(vec![("get_capability", json!({"names": names}))]).await;
    let opened = opened[0]["capabilities"].as_array().unwrap();
    let [search, review, assembly] = &opened[..] else {
        panic!("three capabilities: {opened:?}");
    };
    assert_eq!(search["capability"]["name"], "get_script_takes");
    assert_eq!(review["capability"]["name"], "get_review_range");
    assert_eq!(assembly["guide"], Value::Null);
    let guide = search["guide"]
        .as_str()
        .expect("a guide on get_script_takes");
    assert!(guide.contains("get_review_range"), "{guide}");
    assert!(guide.len() < 2_000, "{} bytes", guide.len());
}

#[tokio::test(flavor = "multi_thread")]
async fn reimporting_a_recording_keeps_its_transcript_and_rounded_word_boundaries() {
    use kinewright_core::{
        Analysis as _, AssetId, AssetTranscript, FrameRounding, Rational, map_frames_with_rounding,
    };

    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut words = super::words("He waits, <34> then makes the pass.");
    // The recognizer ends "then" exactly where "makes" begins at 3.010 seconds.
    let boundary = |rounding| {
        map_frames_with_rounding(
            TimeCode(3_010_000),
            Rational::new(1_000_000, 1).unwrap(),
            Rational::new(24, 1).unwrap(),
            rounding,
        )
        .unwrap()
    };
    words[2].source_end = boundary(FrameRounding::Ceil);
    words[3].source_start = boundary(FrameRounding::Floor);
    let recording = super::record(&words, 24);
    let mut original = media.probe(recording.path()).unwrap();
    original.id = AssetId(11);
    let transcript = AssetTranscript {
        asset: original.id,
        content_sha256: kinewright_media::sha256_file(&original.path).unwrap(),
        source_fps: original.fps,
        words,
    };
    media.register_transcript(&original, transcript).unwrap();
    let mut second = media.probe(recording.path()).unwrap();
    second.id = AssetId(22);
    let mut document = single_clip_document(original);
    document.media_pool.push(second);
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core, media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let found = body(search(&client, 0).await);
    assert_eq!(found["recordings"][1]["searched"], true, "{found}");
    assert_eq!(found["recordings"][1]["same_recording_as"], 11);
    assert_eq!(
        facts(&found, &["asset_id", "duration_ms"]),
        json!([[11, 3833], [22, 3833]])
    );
    for take in found["lines"][0]["takes"].as_array().unwrap() {
        assert_eq!(take["gap"]["ms"], 1500);
    }
    client.cancel().await.unwrap();
    server.shutdown();
}

#[tokio::test(flavor = "multi_thread")]
async fn compared_takes_show_the_pause_a_cut_keeps_through_restore_and_undo() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    // A false start, then the line with a pause of 34 + 2 frames.
    let (_wide, wide) = add_at(
        &media,
        11,
        "He waits. <40> He waits, <34> then makes the pass.",
        24,
    )
    .await;
    // Another meaning, then the line with a pause of 43 + 2 frames.
    let (_side, side) = add_at(
        &media,
        22,
        "He waits, then misses the pass. <40> He waits, <43> then makes the pass.",
        60,
    )
    .await;
    let mut document = single_clip_document(wide);
    document.media_pool.push(side);
    document.tracks[0].clips.clear();
    document.duration = TimeCode::ZERO;
    let track = document.tracks[0].id;
    let core = Core::for_test(document.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let found = body(search(&client, 0).await);
    assert_eq!(found["next_cursor"], Value::Null);
    let line = &found["lines"][0];
    assert_eq!(line["state"], "takes_found");
    assert_eq!(line["takes_total"], 2, "{line}");
    assert_eq!(
        facts(
            &found,
            &["asset_id", "heard", "word_range", "longest_pause"]
        ),
        json!([
            [11, LINE, {"start": 70, "end": 162}, 36],
            [22, LINE, {"start": 110, "end": 211}, 45],
        ])
    );

    let take = &line["takes"][0];
    let plan = body(
        invoke_capability(
            &client,
            "plan_dialogue_assembly",
            json!({
                "target_track_id": track,
                "asset_ids": [take["asset_id"]],
                "source_ranges": [take["source_range"]],
            }),
        )
        .await,
    );
    let end = &plan["resulting_range"]["end"];
    let plan_id = &plan["prepared_edit_plan"]["plan_id"];
    let planned = review(&client, 0, end, Some(plan_id)).await;
    assert_eq!(planned["target"], "prepared_plan");
    assert_eq!(query_document(&core), document);
    let kept = kept_pause(&planned, take);
    assert_eq!(kept, 8_000);

    au5_commit_prepared(&client, &plan).await;
    let cut = query_document(&core);
    let committed = review(&client, 1, end, None).await;
    for evidence in ["cached_words", "audio"] {
        assert_eq!(committed[evidence], planned[evidence], "{evidence}");
    }
    assert_stale(&search(&client, 0).await);
    let stale = json!({
        "expected_revision": 0, "range": {"start": 0, "end": end}, "format": "frames_and_audio"
    });
    assert_stale(&invoke_capability(&client, "get_review_range", stale).await);

    restore_pause(&client, &cut).await;
    let whole = json!(query_document(&core).duration);
    let restored = review(&client, 2, &whole, None).await;
    assert_eq!(kept_pause(&restored, take), 72_000);

    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), cut);
    let undone = review(&client, 3, end, None).await;
    assert_eq!(kept_pause(&undone, take), kept);
    let again = body(search(&client, 3).await);
    assert_eq!(again["lines"], found["lines"]);
    // More frames, yet half the time.
    assert_eq!(
        facts(&again, &["asset_id", "duration_ms", "gap"]),
        json!([
            [11, 3_833, {"left_index": 3, "left": "waits,", "right": "then",
                         "start": 88, "end": 124, "ms": 1_500}],
            [22, 1_683, {"left_index": 7, "left": "waits,", "right": "then",
                         "start": 128, "end": 173, "ms": 750}],
        ])
    );

    client.cancel().await.unwrap();
    server.shutdown();
}
