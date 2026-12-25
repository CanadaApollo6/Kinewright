//! Layer parenting over the real server: an agent links layers, reads the link
//! back, sees the picture move with the parent, and is told what it breaks.
use super::{
    Arc, CallToolRequestParams, CallToolResult, ClipId, Core, Document, FfmpegMediaEngine,
    McpServer, Rational, StreamableHttpClientTransport, TimeCode, invoke_capability, json,
    mo2_solo_png, mo2_solo_solid, mo2_solo_stack, mo3_commit, prepare_plan, query_document,
    resolve_plan_confirmation,
};
use rmcp::ServiceExt as _;

/// A red plate on the left half of the frame that a hidden controller below it
/// can carry.
fn project() -> Document {
    let mut controller = mo2_solo_solid(1, [0, 0, 0], 12);
    let mut plate = mo2_solo_solid(2, [220, 20, 20], 12);
    for (clip, effects) in [
        (
            &mut controller,
            json!([
                {"id": 1, "name": "transform", "parameters": {"x_percent": 0}},
                {"id": 2, "name": "opacity", "parameters": {"percent": 0}}
            ]),
        ),
        (
            &mut plate,
            json!([{"id": 1, "name": "transform", "parameters": {"scale_percent": 25, "x_percent": -25}}]),
        ),
    ] {
        clip.effects = serde_json::from_value(effects).unwrap();
    }
    mo2_solo_stack(
        Document {
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![controller, plate],
    )
}

fn text(reply: &CallToolResult) -> &str {
    &reply.content[0].as_text().unwrap().text
}

fn link(clip: u64, parent: Option<u64>, keep_at: Option<i64>) -> serde_json::Value {
    json!([{"op": "set_clip_parent", "clip": clip, "parent": parent, "keep_at": keep_at}])
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_links_layers_and_the_child_goes_along() {
    let original = project();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    for (operations, reason) in [
        (link(2, Some(2), None), "cannot follow itself"),
        (link(2, Some(9), None), "clip 9"),
        (
            json!([{"op": "set_clip_parent", "clip": 2, "parent": 1}]),
            "keep_at",
        ),
    ] {
        let refused = prepare_plan(&client, 0, operations).await;
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert!(text(&refused).contains(reason), "{refused:?}");
    }
    assert_eq!(query_document(&core), original);

    mo3_commit(&client, 0, link(2, Some(1), Some(0))).await;
    let mut linked = query_document(&core);
    assert_eq!(
        linked.clip(ClipId(2)).unwrap().parent_clip(),
        Some(ClipId(1))
    );
    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    assert!(text(&state).contains(" parent=clip:1"), "{state:?}");

    // The plate is on the left, and half a frame to the right once the
    // controller goes there. On its own it is still carried.
    let seen = async |revision: u64| {
        let solo = json!({"expected_revision": revision, "clip_id": 2, "full_res": true});
        let solo = invoke_capability(&client, "preview_solo", solo).await;
        assert_eq!(solo.is_error, Some(false), "{solo:?}");
        let png = mo2_solo_png(&solo);
        [40, 120].map(|x| png.get_pixel(x, 45).0[0] > 150)
    };
    assert_eq!(seen(1).await, [true, false]);
    let keys = json!([{"op": "set_effect_keyframes", "clip": 1, "effect": 1, "name": "x_percent",
    "curve": {"keyframes": [
        {"at": 0, "value": 0, "interpolation": "linear"},
        {"at": 4, "value": 50, "interpolation": "linear"}
    ]}}]);
    mo3_commit(&client, 1, keys).await;
    assert_eq!(seen(2).await, [false, true]);

    // A plan that puts the two out of step says so before it is made.
    let slide = json!([{"op": "move_clip", "clip": 2, "to_track": 2, "to": 6}]);
    let prepared = prepare_plan(&client, 2, slide).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    let preview = &prepared.structured_content.as_ref().unwrap()["preview"];
    assert_eq!(preview["out_of_step"], json!({"count": 1, "clips": [2]}));

    // The parent cannot go from under its layer, and can once that is free.
    let delete = json!({"op": "delete_clip", "clip": 1});
    let refused = prepare_plan(&client, 2, json!([delete])).await;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    let mut both = link(2, None, Some(11));
    // The controller goes with its track.
    let track = query_document(&core).tracks[0].id.0;
    both.as_array_mut()
        .unwrap()
        .push(json!({"op": "remove_track", "track": track}));
    tokio::join!(
        mo3_commit(&client, 2, both),
        resolve_plan_confirmation(server.confirmations(), true),
    );
    assert_eq!(seen(3).await, [false, true], "it stays where it went");
    linked = query_document(&core);
    assert!(linked.clip(ClipId(1)).is_none());

    client.cancel().await.unwrap();
    server.shutdown();
}
