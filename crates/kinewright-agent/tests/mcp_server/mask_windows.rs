use super::{
    Arc, Core, Document, FfmpegMediaEngine, McpServer, StreamableHttpClientTransport, TimeCode,
    json, mo2_solo_solid, mo2_solo_stack, mo3_commit, prepare_plan, query_document,
};
use kinewright_core::mask_windows;
use kinewright_media::test_support::TempDirectory;
use kinewright_project::{load_document, write_project_document};
use rmcp::ServiceExt as _;

#[tokio::test(flavor = "multi_thread")]
async fn animate_one_window_on_a_screen_keyed_clip() {
    let document = mo2_solo_stack(
        Document {
            duration: TimeCode(30),
            ..Document::default()
        },
        vec![mo2_solo_solid(1, [18, 210, 45], 30)],
    );
    let core = Core::for_test(document).unwrap();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();

    mo3_commit(
        &client,
        0,
        json!([
            {"op": "add_effect", "clip": 1, "effect": {
                "id": 1, "name": "mask", "parameters": {
                    "window_count": 2, "window0_center_x_basis_points": 2500,
                    "window1_shape_token": 2, "window1_center_x_basis_points": 6000
                }
            }},
            {"op": "add_effect", "clip": 1, "effect": {
                "id": 2, "name": "chroma_key", "parameters": {
                    "method_token": 1, "key_green": 210, "screen_removal_percent": 38
                }
            }}
        ]),
    )
    .await;
    let before = query_document(&core);
    let original = &before.tracks[0].clips[0].effects;
    let start = mask_windows(&original[0]).unwrap();
    assert_eq!(start.window_count, 2);
    assert_eq!(start.windows[0].center_x_bp, 2500);
    assert_eq!(start.windows[1].center_x_bp, 6000);

    let key = |at: i64, value: i64| {
        json!({
            "op": "upsert_effect_keyframe", "clip": 1, "effect": 1,
            "name": "window1_center_x_basis_points",
            "key": {"at": at, "value": value, "interpolation": "linear"}
        })
    };
    mo3_commit(&client, 1, json!([key(0, 6000), key(20, 8000)])).await;
    let edited = query_document(&core);
    let directory = TempDirectory::new("masks-wire");
    let path = directory.path("edit.kinewright");
    write_project_document(&edited, &path, None).unwrap();
    let saved = load_document(&path).unwrap().0;
    assert_eq!(saved, edited);
    let effects = &saved.tracks[0].clips[0].effects;
    assert_eq!(effects[1], original[1]);
    assert_eq!(effects[1].name, "chroma_key");
    assert_eq!(effects[1].static_integer_parameter("method_token"), Some(1));
    assert_eq!(
        effects[1].static_integer_parameter("screen_removal_percent"),
        Some(38)
    );
    assert_eq!(effects[0].keyframes.len(), 1);
    for (frame, x) in [(0, 6000), (10, 7000), (20, 8000)] {
        let mask = mask_windows(&effects[0].evaluated_at(TimeCode(frame))).unwrap();
        assert_eq!(mask.window_count, 2);
        assert_eq!(mask.windows[0], start.windows[0]);
        assert!(mask.windows[1].is_ellipse());
        assert_eq!(mask.windows[1].center_x_bp, x);
    }

    let refused = prepare_plan(
        &client,
        2,
        json!([
            key(20, 9000),
            {"op": "set_effect_param", "clip": 1, "effect": 2,
             "name": "screen_removal_percent", "value": 96}
        ]),
    )
    .await;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    let reason = &refused.content[0].as_text().unwrap().text;
    assert!(reason.contains("screen_removal_percent"), "{reason}");
    assert_eq!(query_document(&core), saved);

    client.cancel().await.unwrap();
    server.shutdown();
}
