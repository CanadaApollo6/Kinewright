//! An agent draws an arrow, makes it draw itself, and changes what it is, over
//! the real server.
use super::{
    Arc, BASE64, CallToolRequestParams, CallToolResult, Core, Document, FfmpegMediaEngine,
    McpServer, Rational, StreamableHttpClientTransport, TimeCode, invoke_capability, json,
    mo2_solo_png, mo2_solo_solid, mo2_solo_stack, mo2_solo_start, mo3_commit, prepare_plan,
    query_document,
};
use base64::Engine as _;
use kinewright_core::{
    ClipContent, ClipId, EffectId, LineEnd, Operation, ParamValue, ShapeKind, TrackId, apply_batch,
};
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

/// A red ellipse, half as wide and high as the frame is high, over the plate.
fn ellipse() -> Document {
    let mut document = project();
    let mut operations = vec![Operation::AddShapeClip {
        track: TrackId(2),
        timeline_start: TimeCode::ZERO,
        duration: TimeCode(12),
        shape: ShapeKind::Ellipse,
        effects: Vec::new(),
    }];
    let look = [
        ("width_basis_points", 5_000),
        ("height_basis_points", 5_000),
        ("outline_width_basis_points", 0),
        ("fill_red", 220),
        ("fill_green", 20),
        ("fill_blue", 20),
    ];
    operations.extend(look.map(|(name, value)| Operation::SetEffectParam {
        clip: ClipId(2),
        effect: EffectId(1),
        name: name.to_owned(),
        value: ParamValue::Integer(value),
    }));
    apply_batch(&mut document, &operations).unwrap();
    document
}

/// Red pixels in this part of a picture, and the ones a full ellipse has.
fn red_part(picture: &image::RgbaImage, [left, width, height]: [u32; 3]) -> (f64, f64) {
    let red = (0..height)
        .flat_map(|y| (left..left + width).map(move |x| (x, y)))
        .filter(|(x, y)| {
            let [r, g, ..] = picture.get_pixel(*x, *y).0;
            r > 120 && g < 60
        })
        .count();
    let half = f64::from(height) / 4.0;
    (
        f64::from(u32::try_from(red).unwrap()),
        std::f64::consts::PI * half * half,
    )
}

#[tokio::test(flavor = "multi_thread")]
async fn a_shape_is_shown_alone_and_in_a_storyboard() {
    let (server, client) = mo2_solo_start(ellipse()).await;
    let alone = json!({"expected_revision": 0, "clip_id": 2, "samples": 2});
    let alone = invoke_capability(&client, "preview_solo", alone).await;
    assert_eq!(alone.is_error, Some(false), "{alone:?}");
    let report = alone.structured_content.clone().unwrap();
    assert_eq!(
        (report["context"].clone(), report["emitted"].clone()),
        (json!("isolated"), json!(2))
    );
    let strip = mo2_solo_png(&alone);
    assert_eq!(strip.dimensions(), (320, 90));
    for left in [0, 160] {
        let (red, whole) = red_part(&strip, [left, 160, 90]);
        assert!((red - whole).abs() < 0.1 * whole, "{red} of {whole}");
        // The plate under it is not there.
        assert_eq!(strip.get_pixel(left + 2, 2).0[..3], [0, 0, 0]);
    }

    let board = json!({"frame_count": 2, "max_width": 160});
    let board = invoke_capability(&client, "get_timeline_storyboard", board).await;
    assert_eq!(board.is_error, Some(false), "{board:?}");
    let png = (board.content.iter()).find_map(|block| block.as_image());
    let png = BASE64.decode(&png.unwrap().data).unwrap();
    let board = image::load_from_memory(&png).unwrap().to_rgba8();
    assert_eq!(board.height(), 90);
    for left in [0, board.width() - 160] {
        let (red, whole) = red_part(&board, [left, 160, 90]);
        assert!((red - whole).abs() < 0.1 * whole, "{red} of {whole}");
        let [r, g, b, _] = board.get_pixel(left + 2, 20).0;
        assert!(r == g && g == b && r > 0, "the plate: {r} {g} {b}");
    }
    client.cancel().await.unwrap();
    server.shutdown();
}
