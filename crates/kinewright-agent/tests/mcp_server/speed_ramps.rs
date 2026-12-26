use super::{
    Arc, ClipId, Command, Core, FfmpegMediaEngine, McpServer, StreamableHttpClientTransport,
    TimeCode, au5_commit_prepared, edit_plan_document, invoke_capability, json, query_document,
};
use kinewright_core::{Operation, SpeedLine, clip_time_map};
use kinewright_media::test_support::TempDirectory;
use kinewright_project::{load_document, write_project_document};
use rmcp::ServiceExt as _;

#[tokio::test(flavor = "multi_thread")]
async fn reversed_ramp_matches_preview_through_history_and_reopen() {
    let mut original = edit_plan_document();
    let mut target = original.tracks[0].clips[0].clone();
    let mut intro = target.clone();
    intro.id = ClipId(2);
    let mut outro = target.clone();
    outro.id = ClipId(3);
    outro.timeline_start = TimeCode(150);
    let mut line = SpeedLine::of(&original, &target).unwrap();
    line.reverse().unwrap();
    target.time_remap = Some(Box::new(line.remap()));
    target.timeline_start = TimeCode(60);
    original.tracks[0].clips = vec![intro, target, outro];
    original.duration = TimeCode(210);

    let core = Core::for_test(original.clone()).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let reply = invoke_capability(
        &client,
        "plan_speed_ramp",
        json!({
            "expected_revision": 0, "clip_id": 1, "moment": 90,
            "slow_percent": 50, "slow_frames": 16, "ramp_in_frames": 8, "ramp_out_frames": 8
        }),
    )
    .await;
    assert_eq!(reply.is_error, Some(false), "{reply:?}");
    let plan = reply.structured_content.unwrap();
    assert_eq!(query_document(&core), original);

    // Each 8-frame ramp covers 6 source frames. The middle 16 cover 8.
    // Replacing 20 frames with 32 adds 12, all inside the gap before the outro.
    assert_eq!(plan["duration"], json!({"was": 60, "now": 72}));
    assert_eq!(plan["ramp"], json!({"start": 80, "end_exclusive": 112}));
    assert_eq!(plan["slow"], json!({"start": 88, "end_exclusive": 104}));
    assert_eq!(plan["moment"], json!({"was": 90, "now": 96}));

    let operations: Vec<Operation> = serde_json::from_value(plan["operations"].clone()).unwrap();
    let [
        Operation::SetClipTimeRemap {
            clip: ClipId(1),
            remap,
        },
    ] = operations.as_slice()
    else {
        panic!("unexpected ramp edits: {operations:?}");
    };
    let mut expected = original.clone();
    expected.tracks[0].clips[1].time_remap = Some(Box::new(remap.clone()));
    au5_commit_prepared(&client, &plan).await;
    let committed = query_document(&core);
    assert_eq!(committed, expected);

    // Reverse starts at 59. At the slow entry it has travelled 20 + 6 frames.
    let clip = committed.clip(ClipId(1)).unwrap();
    let map = clip_time_map(committed.fps, clip).unwrap();
    for (timeline, source) in [(80, 39), (88, 33), (96, 29), (104, 25), (112, 19), (131, 0)] {
        let local = TimeCode(timeline - clip.timeline_start.0);
        let shown = map
            .moment(&clip.source_range, local, committed.fps)
            .unwrap();
        assert_eq!(shown.frame, TimeCode(source), "timeline frame {timeline}");
    }

    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), original);
    core.request(Command::Redo).unwrap();
    let redone = query_document(&core);
    assert_eq!(redone, expected);
    let directory = TempDirectory::new("reversed-ramp");
    let path = directory.path("edit.kinewright");
    write_project_document(&redone, &path, None).unwrap();
    assert_eq!(load_document(&path).unwrap().0, expected);

    client.cancel().await.unwrap();
    server.shutdown();
}
