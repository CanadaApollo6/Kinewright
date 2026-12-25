//! An agent draws an arrow, makes it draw itself, and changes what it is, over
//! the real server.
use super::{
    Arc, BASE64, CallToolRequestParams, CallToolResult, Core, Document, FfmpegMediaEngine,
    McpServer, Rational, StreamableHttpClientTransport, TimeCode, invoke_capability, json,
    mo2_solo_solid, mo2_solo_stack, mo3_commit, prepare_plan, query_document,
};
use base64::Engine as _;
use kinewright_core::{ClipContent, LineEnd, ShapeKind};
use rmcp::{RoleClient, ServiceExt as _, service::RunningService};

/// A dark plate under an empty track.
fn project() -> Document {
    let mut document = mo2_solo_stack(
        Document {
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![mo2_solo_solid(1, [20, 20, 20], 12)],
    );
    let mut top = document.tracks[0].clone();
    top.id = kinewright_core::TrackId(2);
    top.clips.clear();
    document.tracks.push(top);
    document
}

fn text(reply: &CallToolResult) -> &str {
    &reply.content[0].as_text().unwrap().text
}

/// How far to the right the picture at a frame is red, in pixels of 160.
async fn reach(client: &RunningService<RoleClient, ()>, frame: i64) -> u32 {
    let reply = invoke_capability(client, "get_frame_at", json!({"timecode": frame})).await;
    assert_eq!(reply.is_error, Some(false), "{reply:?}");
    let png = (reply.content.iter())
        .find_map(|block| block.as_image())
        .unwrap();
    let image = image::load_from_memory(&BASE64.decode(&png.data).unwrap())
        .unwrap()
        .to_rgba8();
    let last = (0..image.width()).rfind(|x| image.get_pixel(*x, image.height() / 2).0[0] > 150);
    last.map_or(0, |x| (x + 1) * 160 / image.width())
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_draws_an_arrow_that_draws_itself() {
    let original = project();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let add = |shape: serde_json::Value, effects: serde_json::Value| json!([{"op": "add_shape_clip", "track": 2, "timeline_start": 0, "duration": 12, "shape": shape, "effects": effects}]);

    // Refused, each saying what is wrong, and nothing changes.
    let off = json!([{"id": 1, "name": "shape", "parameters": {}, "enabled": false}]);
    let solid = json!([{"op": "set_shape_kind", "clip": 1, "shape": "ellipse"}]);
    for (operations, reason) in [
        (
            add(json!({"polygon": {"sides": 2}}), json!([])),
            "3 to 12 sides",
        ),
        (add(json!("ellipse"), off), "cannot be turned off"),
        (solid, "clip 1"),
    ] {
        let refused = prepare_plan(&client, 0, operations).await;
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert!(text(&refused).contains(reason), "{refused:?}");
    }
    assert_eq!(query_document(&core), original);

    let arrow = json!({"line": {"start": "flat", "end": "arrow"}});
    let look = json!([{"id": 1, "name": "shape", "parameters": {
        "width_basis_points": 12_000, "outline_width_basis_points": 600,
        "outline_red": 230, "outline_green": 30, "outline_blue": 30
    }}]);
    mo3_commit(&client, 0, add(arrow, look)).await;
    let drawn = json!([{"op": "set_effect_keyframes", "clip": 2, "effect": 1,
    "name": "drawn_basis_points", "curve": {"keyframes": [
        {"at": 0, "value": 0, "interpolation": "linear"},
        {"at": 10, "value": 10_000, "interpolation": "linear"}
    ]}}]);
    mo3_commit(&client, 1, drawn).await;
    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    assert!(text(&state).contains("shape=line:flat,arrow"), "{state:?}");
    assert!(text(&state).contains("width_basis_points"), "{state:?}");

    let mut reached = Vec::new();
    for frame in [0, 5, 10] {
        reached.push(reach(&client, frame).await);
    }
    // 108 pixels wide in the middle of 160.
    assert_eq!(reached[0], 0);
    assert!(reached[1].abs_diff(80) <= 3, "{reached:?}");
    assert!(reached[2].abs_diff(133) <= 2, "{reached:?}");

    let double = json!({"line": {"start": "round", "end": "round"}});
    let kind = json!([{"op": "set_shape_kind", "clip": 2, "shape": double}]);
    mo3_commit(&client, 2, kind).await;
    let document = query_document(&core);
    assert_eq!(
        document.tracks[1].clips[0].content,
        ClipContent::Shape(ShapeKind::Line {
            start: LineEnd::Round,
            end: LineEnd::Round,
        })
    );
    // Its look cannot be taken away.
    let removed = json!([{"op": "remove_effect", "clip": 2, "effect": 1}]);
    let removed = prepare_plan(&client, 3, removed).await;
    assert!(text(&removed).contains("cannot be removed"), "{removed:?}");

    client.cancel().await.unwrap();
    server.shutdown();
}
