//! From a script and transcripts to an assembled cut, through the real server.
//! The words are synthetic and the voice is a tone.

use super::{
    Analysis, Arc, AssetId, Command, Core, Document, Duration, FfmpegMediaEngine, GeneratedMedia,
    MANAGED_BT709_ENCODE_ARGUMENTS, McpServer, MediaAsset, StreamableHttpClientTransport, TimeCode,
    au5_commit_prepared, invoke_capability, json, query_document, single_clip_document,
};
use kinewright_core::{AssetTranscript, SilenceStatus, TranscriptWord};
use rmcp::ServiceExt as _;

#[path = "take_comparison.rs"]
mod take_comparison;

/// Words of eight frames, two frames apart. `<40>` adds a 40-frame pause.
fn words(text: &str) -> Vec<TranscriptWord> {
    let mut at = 10;
    let mut words = Vec::new();
    for item in text.split_whitespace() {
        if let Some(pause) = item.strip_prefix('<').and_then(|p| p.strip_suffix('>')) {
            at += pause.parse::<i64>().unwrap();
            continue;
        }
        words.push(TranscriptWord {
            text: item.to_owned(),
            source_start: TimeCode(at),
            source_end: TimeCode(at + 8),
            speaker: None,
        });
        at += 10;
    }
    words
}

/// A ten-second recording with a tone wherever a word is.
fn record(words: &[TranscriptWord], fps: u32) -> GeneratedMedia {
    let spoken: Vec<_> = words
        .iter()
        .map(|word| {
            format!(
                "between(t*{fps},{},{})",
                word.source_start.0, word.source_end.0
            )
        })
        .collect();
    let tone = format!(
        "aevalsrc='0.4*sin(2*PI*330*t)*({})':s=48000:d=10",
        spoken.join("+")
    );
    let picture = format!("color=gray:s=160x90:r={fps}:d=10");
    let mut args = vec!["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &tone];
    args.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    args.extend(["-c:a", "aac", "-t", "10"]);
    GeneratedMedia::ffmpeg("script-takes", &args, "mp4")
}

async fn add(
    media: &kinewright_media::SessionMedia,
    id: u64,
    text: &str,
) -> (GeneratedMedia, MediaAsset) {
    add_at(media, id, text, 30).await
}

async fn add_at(
    media: &kinewright_media::SessionMedia,
    id: u64,
    text: &str,
    fps: u32,
) -> (GeneratedMedia, MediaAsset) {
    let words = words(text);
    let recording = record(&words, fps);
    let mut asset = media.probe(recording.path()).unwrap();
    asset.id = AssetId(id);
    let transcript = AssetTranscript {
        asset: asset.id,
        content_sha256: kinewright_media::sha256_file(&asset.path).unwrap(),
        source_fps: asset.fps,
        words,
    };
    media.register_transcript(&asset, transcript).unwrap();
    media.request_silence_detection(asset.clone());
    for _ in 0..600 {
        if matches!(media.silence_status(&asset), SilenceStatus::Ready(_)) {
            return (recording, asset);
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!(
        "silence analysis did not finish: {:?}",
        media.silence_status(&asset)
    );
}

const SCRIPT: &str = "# Open day\n\nThe garden opens at 9. Bring a hat\nand water.\n\n\
                      [pause: 1s]\n\nWe close when it rains. Call before you visit.\n";

/// Line 1, line 2 without most of its pause, and line 3.
fn assert_cut_keeps_every_word(document: &Document) {
    let placed: Vec<_> = document.tracks[0]
        .clips
        .iter()
        .map(|clip| {
            (
                clip.asset.0,
                clip.source_range.start.0,
                clip.source_range.end.0,
            )
        })
        .collect();
    let [opening, hat, water, closing] = placed[..] else {
        panic!("the long pause should split line 2 into two clips: {placed:?}");
    };
    assert_eq!((opening, closing), ((1, 187, 241), (1, 7, 61)));
    assert_eq!((hat.0, hat.1), (2, 77));
    assert_eq!((water.0, water.2), (2, 197));
    // Every word stays, and most of the 68-frame pause goes.
    assert!((108..=120).contains(&hat.2), "{placed:?}");
    assert!((164..=176).contains(&water.1), "{placed:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn chosen_script_takes_become_a_cut_in_script_order() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    // Line 3, line 1 with the wrong hour, then line 1.
    let (_first, one) = add(
        &media,
        1,
        "We close when it rains. <40> The garden opens at eight. <40> The garden opens at nine.",
    )
    .await;
    // A false start of line 2, then line 2 with a long pause inside.
    let (_second, two) = add(
        &media,
        2,
        "Bring a hat. <40> Bring a hat <66> and water. <40> Thank you.",
    )
    .await;
    let mut document = single_clip_document(one);
    document.media_pool.push(two);
    document.tracks[0].clips.clear();
    document.duration = TimeCode::ZERO;
    let track = document.tracks[0].id;
    let core = Core::for_test(document).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let ask = |revision: u64| {
        json!({
            "expected_revision": revision, "script": SCRIPT, "format": "markdown", "asset_ids": [1, 2]
        })
    };
    let stale = invoke_capability(&client, "get_script_takes", ask(7)).await;
    assert_eq!(stale.is_error, Some(true));
    let found = invoke_capability(&client, "get_script_takes", ask(0)).await;
    assert_eq!(found.is_error, Some(false), "{found:?}");
    let body = found.structured_content.unwrap();
    assert_eq!(body["timeline_revision"], 0);
    assert_eq!(body["summary"]["takes_found"], 3);
    assert_eq!(body["summary"]["no_complete_take"], json!([4]));
    let lines = body["lines"].as_array().unwrap();
    let takes: Vec<_> = lines[..3]
        .iter()
        .map(|line| {
            let takes = line["takes"].as_array().unwrap();
            assert_eq!(takes.len(), 1, "{line}");
            &takes[0]
        })
        .collect();
    let ranges: Vec<_> = takes
        .iter()
        .map(|take| {
            (
                &take["asset_id"],
                &take["word_range"],
                &take["source_range"],
            )
        })
        .collect();
    // 100 ms is three frames at 30 frames a second.
    assert_eq!(
        json!(ranges),
        json!([
            [1, {"start": 190, "end": 238}, {"start": 187, "end": 241}],
            [2, {"start": 80, "end": 194}, {"start": 77, "end": 197}],
            [1, {"start": 10, "end": 58}, {"start": 7, "end": 61}],
        ])
    );
    assert_eq!(takes[1]["longest_pause"], 68);
    assert_eq!(takes[1]["check"], json!(["long_pause"]));
    assert_eq!(lines[2]["cues"][0]["kind"], "pause");

    let plan = invoke_capability(
        &client,
        "plan_dialogue_assembly",
        json!({
            "target_track_id": track,
            "asset_ids": takes.iter().map(|take| &take["asset_id"]).collect::<Vec<_>>(),
            "source_ranges": takes.iter().map(|take| &take["source_range"]).collect::<Vec<_>>(),
        }),
    )
    .await;
    assert_eq!(plan.is_error, Some(false), "{plan:?}");
    let body = plan.structured_content.unwrap();
    assert!(query_document(&core).tracks[0].clips.is_empty());
    au5_commit_prepared(&client, &body).await;

    assert_cut_keeps_every_word(&query_document(&core));

    client.cancel().await.unwrap();
    server.shutdown();
}

async fn assemble_take(
    transcript: &str,
    mut args: serde_json::Value,
) -> (Vec<std::ops::Range<i64>>, serde_json::Value) {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let (_recording, asset) = add(&media, 1, transcript).await;
    let mut document = single_clip_document(asset);
    document.tracks[0].clips.clear();
    document.duration = TimeCode::ZERO;
    args["target_track_id"] = json!(document.tracks[0].id);
    let core = Core::for_test(document.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    let found = invoke_capability(
        &client,
        "get_script_takes",
        json!({
            "expected_revision": 0, "asset_ids": [1], "format": "markdown",
            "script": "He waits then makes the pass.",
        }),
    )
    .await;
    assert_eq!(found.is_error, Some(false), "{found:?}");
    let body = found.structured_content.unwrap();
    let take = &body["lines"][0]["takes"][0];
    assert_eq!(take["asset_id"], 1, "{body}");
    args["asset_ids"] = json!([take["asset_id"]]);
    args["source_ranges"] = json!([take["source_range"]]);
    let plan = invoke_capability(&client, "plan_dialogue_assembly", args).await;
    assert_eq!(plan.is_error, Some(false), "{plan:?}");
    let body = plan.structured_content.unwrap();
    au5_commit_prepared(&client, &body).await;
    let committed = query_document(&core);
    let mut placed = Vec::new();
    let mut at = 0;
    for clip in &committed.tracks[0].clips {
        assert_eq!(clip.asset, AssetId(1));
        assert_eq!(clip.timeline_start, TimeCode(at));
        let source = clip.source_range.start.0..clip.source_range.end.0;
        at += source.end - source.start;
        placed.push(source);
    }
    assert_eq!(body["resulting_range"], json!({"start": 0, "end": at}));
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), document);
    client.cancel().await.unwrap();
    server.shutdown();

    let selection = &body["selections"][0];
    assert_eq!(selection["kept_source_ranges"], json!(placed));
    (placed, selection["filler_bridges"].clone())
}

#[tokio::test(flavor = "multi_thread")]
async fn dialogue_cleanup_keeps_the_word_between_two_fillers() {
    let spoken = "He um waits uh then makes the pass.";
    let (placed, bridges) =
        assemble_take(spoken, json!({"retained_pause_source_frames": 32})).await;
    assert_eq!(bridges, json!([]));
    for word in words(spoken) {
        let keep = !matches!(word.text.as_str(), "um" | "uh");
        for frame in word.source_start.0..word.source_end.0 {
            assert_eq!(
                placed.iter().any(|range| range.contains(&frame)),
                keep,
                "{} at frame {frame}, kept {placed:?}",
                word.text,
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn dialogue_cleanup_ignores_filler_bridges_after_the_selected_take() {
    let (placed, bridges) = assemble_take(
        "He waits then makes the pass. <40> We um score.",
        json!({"maximum_filler_bridge_pause_source_frames": 0}),
    )
    .await;
    assert_eq!(placed.len(), 1, "{placed:?}");
    assert_eq!(placed[0], 7..71, "bridges {bridges}");
    assert_eq!(bridges, json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn dialogue_cleanup_stops_filler_padding_at_speech() {
    let (placed, _) = assemble_take(
        "He um waits uh then makes the pass.",
        json!({"filler_padding_source_frames": 3}),
    )
    .await;
    assert_eq!(placed, [7..18, 30..38, 50..91]);
}

#[tokio::test(flavor = "multi_thread")]
async fn dialogue_cleanup_reports_no_bridges_when_keeping_fillers() {
    let (placed, bridges) = assemble_take(
        "He um waits uh then makes the pass.",
        json!({
            "remove_fillers": false,
            "maximum_filler_bridge_pause_source_frames": 0,
            "retained_pause_source_frames": 32
        }),
    )
    .await;
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0], 7..91);
    assert_eq!(bridges, json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn dialogue_cleanup_reports_only_the_bridge_inside_the_take() {
    let (placed, bridges) = assemble_take(
        "Ahead uh. <40> He um waits then makes the pass.",
        json!({"maximum_filler_bridge_pause_source_frames": 2}),
    )
    .await;
    assert_eq!(placed, [67..79, 89..141], "{bridges}");
    assert_eq!(bridges.as_array().unwrap().len(), 1);
    let bridge = &bridges[0];
    assert_eq!(bridge["measurement"], "acoustic_silence");
    assert_eq!(bridge["source_start"], 78);
    assert_eq!(bridge["source_end"], 90);
    assert_eq!(bridge["cut_start"], placed[0].end);
    assert_eq!(bridge["cut_end"], placed[1].start);
    assert_eq!(bridge["retained_pause_source_frames"], 2);
}
