//! An agent adds a blur, a glow and a shadow over the real server and sees them.
use super::{
    Arc, BASE64, CallToolResult, Core, Document, FfmpegMediaEngine, McpServer, Rational,
    StreamableHttpClientTransport, TimeCode, invoke_capability, json, mo2_solo_solid,
    mo2_solo_stack, mo3_commit, prepare_plan, query_document,
};
use base64::Engine as _;
use kinewright_core::{EffectId, PictureEffect};
use rmcp::ServiceExt as _;

/// A white card half the size of the frame over a grey one.
fn project() -> Document {
    let mut card = mo2_solo_solid(2, [255, 255, 255], 12);
    card.effects.push(
        serde_json::from_value(json!({
            "id": 1, "name": "transform", "parameters": {"scale_percent": 50}
        }))
        .unwrap(),
    );
    mo2_solo_stack(
        Document {
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![mo2_solo_solid(1, [128, 128, 128], 12), card],
    )
}

fn text(reply: &CallToolResult) -> &str {
    &reply.content[0].as_text().unwrap().text
}

fn picture(reply: &CallToolResult) -> image::RgbaImage {
    let png = (reply.content.iter())
        .find_map(|block| block.as_image())
        .unwrap_or_else(|| panic!("no picture in {reply:?}"));
    image::load_from_memory(&BASE64.decode(&png.data).unwrap())
        .unwrap()
        .to_rgba8()
}

#[tokio::test(flavor = "multi_thread")]
async fn an_agent_adds_picture_effects_with_keys() {
    let original = project();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let add = |id: u64, name: &str, values: serde_json::Value| {
        json!({"op": "add_effect", "clip": 2, "effect": {
            "id": id, "name": name, "parameters": values
        }})
    };

    let far = add(2, "gaussian_blur", json!({"radius_basis_points": 2_501}));
    let refused = prepare_plan(&client, 0, json!([far])).await;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    assert!(
        text(&refused).contains("radius_basis_points"),
        "{refused:?}"
    );
    assert_eq!(query_document(&core), original);

    let shadow = json!({
        "distance_basis_points": 1_500, "angle_centidegrees": 18_000,
        "softness_basis_points": 0, "opacity_percent": 100
    });
    let key = |at: i64, value: i64| {
        json!({"op": "upsert_effect_keyframe", "clip": 2, "effect": 2,
            "name": "radius_basis_points",
            "key": {"at": at, "value": value, "interpolation": "linear"}})
    };
    let plan = json!([
        add(2, "gaussian_blur", json!({"edge_token": 1})),
        key(0, 0),
        key(10, 1_000),
        add(3, "drop_shadow", shadow),
    ]);
    mo3_commit(&client, 0, plan).await;
    let edited = query_document(&core);
    let effects = &edited.tracks[1].clips[0].effects;
    assert_eq!(effects[1].id, EffectId(2));
    assert_eq!(PictureEffect::of(&effects[1], Some(TimeCode(0))), None);
    assert!(PictureEffect::of(&effects[1], Some(TimeCode(5))).is_some());

    // The card ends at row 67 and its shadow falls 13 rows below that.
    let frame = json!({"expected_revision": 1, "clip_id": 2, "full_res": true, "context": "below"});
    let seen = invoke_capability(&client, "preview_solo", frame).await;
    assert_eq!(seen.is_error, Some(false), "{seen:?}");
    let seen = picture(&seen);
    let at = |share: f32| {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_precision_loss,
            clippy::cast_sign_loss
        )]
        let y = (seen.height() as f32 * share) as u32;
        seen.get_pixel(seen.width() / 2, y).0
    };
    assert!(at(0.5)[0] > 240, "the card: {:?}", at(0.5));
    assert!(at(0.82)[..3] == [0, 0, 0], "its shadow: {:?}", at(0.82));

    client.cancel().await.unwrap();
    server.shutdown();
}
