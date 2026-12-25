use super::{
    Arc, Command, Core, Document, FfmpegMediaEngine, McpServer, StreamableHttpClientTransport,
    TimeCode, commit_request, invoke_capability, json, mo2_solo_solid, mo2_solo_stack, mo3_commit,
    mo3_open_shot, prepare_plan, query_document,
};
use kinewright_core::CompositeId;
use rmcp::ServiceExt as _;

/// Read the format, change the size with a shot in it, meet the refusal of a
/// new rate, and undo, over the real server.
#[tokio::test(flavor = "multi_thread")]
async fn an_agent_reads_and_changes_the_project_format() {
    let original = mo2_solo_stack(
        Document {
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![
            mo2_solo_solid(1, [200, 20, 20], 12),
            mo2_solo_solid(2, [20, 200, 20], 12),
        ],
    );
    let (width, height) = original.resolution;
    let fps = original.fps;
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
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
    mo3_commit(&client, 1, format(size, fps.numerator())).await;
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
