//! MO5: an agent gives a clip the shape of another track over the real server.
use super::{
    Arc, BASE64, CallToolRequestParams, CallToolResult, Core, Document, FfmpegMediaEngine,
    McpServer, Rational, StreamableHttpClientTransport, TimeCode, TrackId, TrackKind,
    invoke_capability, json, mo2_solo_adjustment, mo2_solo_png, mo2_solo_solid, mo2_solo_stack,
    mo2_solo_start, mo3_commit, prepare_plan, query_document,
};
use base64::Engine as _;
use kinewright_core::{Command, MatteChannel, TrackMatte};
use rmcp::ServiceExt as _;

/// An orange picture under a grey card that covers the middle of the frame.
fn project() -> Document {
    let mut card = mo2_solo_solid(2, [128, 128, 128], 12);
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
        vec![mo2_solo_solid(1, [240, 144, 48], 12), card],
    )
}

fn text(reply: &CallToolResult) -> &str {
    &reply.content[0].as_text().unwrap().text
}

/// The middle and a corner of the picture in a reply.
fn seen(reply: &CallToolResult) -> [[u8; 4]; 2] {
    let png = (reply.content.iter())
        .find_map(|block| block.as_image())
        .unwrap_or_else(|| panic!("no picture in {reply:?}"));
    let image = image::load_from_memory(&BASE64.decode(&png.data).unwrap())
        .unwrap()
        .to_rgba8();
    [(image.width() / 2, image.height() / 2), (2, 2)].map(|(x, y)| image.get_pixel(x, y).0)
}

#[tokio::test(flavor = "multi_thread")]
async fn mo5_an_agent_sets_reads_and_clears_a_track_matte() {
    let original = project();
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let matte = |clip: u64, matte: serde_json::Value| json!([{"op": "set_clip_track_matte", "clip": clip, "matte": matte}]);

    // Refused, each saying what is wrong, and nothing changes.
    for (clip, value, reason) in [
        (
            1,
            json!({"track": 1}),
            "cannot be the matte for its own clips",
        ),
        (1, json!({"track": 9}), "track 9"),
        (
            1,
            json!({"track": 2, "channel": "red"}),
            "`alpha` or `luma`",
        ),
        (7, json!({"track": 2}), "clip 7"),
    ] {
        let refused = prepare_plan(&client, 0, matte(clip, value)).await;
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert!(
            text(&refused).to_lowercase().contains(reason),
            "{refused:?}"
        );
    }
    assert_eq!(query_document(&core), original);

    let set = matte(1, json!({"track": 2, "channel": "luma", "invert": true}));
    mo3_commit(&client, 0, set).await;
    assert_eq!(
        query_document(&core).tracks[0].clips[0].track_matte,
        Some(TrackMatte {
            track: TrackId(2),
            channel: MatteChannel::Luma,
            invert: true,
        })
    );
    let state = client
        .call_tool(CallToolRequestParams::new("get_timeline_state"))
        .await
        .unwrap();
    assert!(
        text(&state).contains(" matte=track:2,luma,inverted"),
        "{state:?}"
    );

    // On its own the clip is still shaped: about half there in the middle.
    let solo = json!({"expected_revision": 1, "clip_id": 1, "full_res": true});
    let solo = invoke_capability(&client, "preview_solo", solo).await;
    assert_eq!(solo.is_error, Some(false), "{solo:?}");
    let [middle, corner] = seen(&solo);
    assert!(corner[0] > 230 && corner[2] < 60, "{corner:?}");
    assert!(middle[0] > 120 && middle[0] < 200, "{middle:?}");

    let range = json!({"expected_revision": 1, "range": {"start": 0, "end": 12}, "format": "frames_and_audio"});
    let review = invoke_capability(&client, "get_review_range", range).await;
    assert_eq!(review.is_error, Some(false), "{review:?}");
    let manifest = review.structured_content.unwrap();
    assert_eq!(
        manifest["landmarks"][0]["layers"],
        json!([{"clip_id": 1, "track_matte": {
            "track_id": 2, "channel": "luma", "invert": true, "shows": {"clip_id": 2}
        }}])
    );

    // The track cannot go while it is used, and clearing puts it all back.
    let removed = prepare_plan(&client, 1, json!([{"op": "remove_track", "track": 2}])).await;
    assert_eq!(removed.is_error, Some(true), "{removed:?}");
    mo3_commit(&client, 1, matte(1, json!(null))).await;
    assert_eq!(query_document(&core), original);
    core.request(Command::Undo).unwrap();
    assert!(
        query_document(&core).tracks[0].clips[0]
            .track_matte
            .is_some()
    );
    assert_eq!(original.tracks[1].kind, TrackKind::Video);

    client.cancel().await.unwrap();
    server.shutdown();
}

/// A track that only shapes other clips stays off the picture when a clip above
/// it is shown on its own, whether that clip uses it or another one does.
#[tokio::test(flavor = "multi_thread")]
async fn mo5_a_solo_does_not_uncover_a_matte_track() {
    let mut circle = mo2_solo_solid(2, [255, 255, 255], 12);
    circle.effects.push(
        serde_json::from_value(json!({
            "id": 1, "name": "transform", "parameters": {"scale_percent": 50}
        }))
        .unwrap(),
    );
    let shape = Some(TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Alpha,
        invert: false,
    });
    let red = mo2_solo_solid(1, [160, 40, 40], 12);
    let green = mo2_solo_solid(4, [20, 220, 20], 12);
    for used_by_the_adjustment in [true, false] {
        let mut lift = mo2_solo_adjustment(3, 12);
        let mut above = green.clone();
        let user = if used_by_the_adjustment {
            &mut lift
        } else {
            &mut above
        };
        user.track_matte = shape;
        let document = mo2_solo_stack(
            Document {
                fps: Rational::new(30, 1).unwrap(),
                resolution: (160, 90),
                duration: TimeCode(12),
                ..Document::default()
            },
            vec![red.clone(), circle.clone(), lift, above],
        );
        let (server, client) = mo2_solo_start(document).await;
        let solo = json!({"expected_revision": 0, "clip_id": 3, "full_res": true});
        let solo = invoke_capability(&client, "preview_solo", solo).await;
        assert_eq!(solo.is_error, Some(false), "{solo:?}");
        let pair = mo2_solo_png(&solo);
        let [middle, corner, lifted, outside] =
            [(80, 45), (2, 2), (80, 135), (2, 92)].map(|(x, y)| pair.get_pixel(x, y).0);
        assert_eq!(middle, corner, "nothing covers the red before");
        assert!(lifted[0] > corner[0] + 30, "{lifted:?} over {corner:?}");
        let expected = if used_by_the_adjustment {
            corner
        } else {
            lifted
        };
        assert_eq!(outside, expected);
        client.cancel().await.unwrap();
        server.shutdown();
    }
}

/// Shown over what is below it, a clip that shapes a lower one is seen itself,
/// over the layers that it does not shape.
#[tokio::test(flavor = "multi_thread")]
async fn mo5_a_solo_of_a_matte_below_shows_the_matte_itself() {
    let red = mo2_solo_solid(1, [160, 40, 40], 12);
    let mut green = mo2_solo_solid(2, [20, 220, 20], 12);
    green.track_matte = Some(TrackMatte {
        track: TrackId(3),
        channel: MatteChannel::Alpha,
        invert: false,
    });
    let mut card = mo2_solo_solid(3, [240, 240, 240], 12);
    card.effects.push(
        serde_json::from_value(json!({
            "id": 1, "name": "transform", "parameters": {"scale_percent": 50}
        }))
        .unwrap(),
    );
    let document = mo2_solo_stack(
        Document {
            fps: Rational::new(30, 1).unwrap(),
            resolution: (160, 90),
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![red, green, card],
    );
    let (server, client) = mo2_solo_start(document).await;
    let solo = json!({"expected_revision": 0, "clip_id": 3, "context": "below", "full_res": true});
    let solo = invoke_capability(&client, "preview_solo", solo).await;
    assert_eq!(solo.is_error, Some(false), "{solo:?}");
    let [middle, corner] = seen(&solo);
    assert!(middle[0] > 220 && middle[2] > 220, "the card: {middle:?}");
    assert!(corner[0] > 130 && corner[1] < 70, "the red: {corner:?}");
    client.cancel().await.unwrap();
    server.shutdown();
}
