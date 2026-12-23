use super::{
    Analysis, Arc, CallToolRequestParams, ClipId, Command, Core, Document, FfmpegMediaEngine,
    McpServer, StreamableHttpClientTransport, TimeCode, Track, TrackId, TrackKind,
    invoke_capability, json, query_document,
};
use kinewright_core::{Operation, SolidColor, Title, TitlePosition, apply_batch};
use rmcp::ServiceExt as _;

fn moving_subject() -> Document {
    let mut doc = Document {
        resolution: (320, 180),
        tracks: [1, 2]
            .map(|id| Track {
                id: TrackId(id),
                kind: TrackKind::Video,
                clips: vec![],
                name: None,
                sync_lock: true,
            })
            .into(),
        ..Document::default()
    };
    apply_batch(
        &mut doc,
        &[
            Operation::AddSolidClip {
                track: TrackId(1),
                timeline_start: TimeCode::ZERO,
                duration: TimeCode(9),
                color: SolidColor { r: 0, g: 255, b: 0 },
            },
            Operation::AddTitle {
                track: TrackId(2),
                at: TimeCode(1),
                duration: TimeCode(7),
                title: Title {
                    text: "A".into(),
                    position: TitlePosition::Top,
                    background_scrim: false,
                    ..Title::default()
                },
            },
            Operation::AddEffect {
                clip: ClipId(1),
                effect: serde_json::from_value(json!({
                    "id":1, "name":"transform", "parameters":{"scale_percent":10},
                    "keyframes":{"x_basis_points":{"keyframes":[
                        {"at":0,"value":-2000,"interpolation":"linear"},
                        {"at":8,"value":2000,"interpolation":"linear"}
                    ]},"y_basis_points":{"keyframes":[
                        {"at":0,"value":0,"interpolation":"linear"},
                        {"at":8,"value":2000,"interpolation":"linear"}
                    ]}}
                }))
                .unwrap(),
            },
        ],
    )
    .unwrap();
    doc
}

fn centers(media: &dyn Analysis, document: &Arc<Document>, at: i64) -> [[i64; 2]; 2] {
    let frame = media
        .thumbnail_for_document(Arc::clone(document), TimeCode(at), 320)
        .unwrap();
    let mut sums = [[0; 2]; 2];
    let mut counts = [0; 2];
    for (i, pixel) in frame.pixels.as_chunks::<4>().0.iter().enumerate() {
        if pixel[1] > 180 {
            let index = usize::from(pixel[0] > 180);
            sums[index][0] += i64::try_from(i % frame.width as usize).unwrap();
            sums[index][1] += i64::try_from(i / frame.width as usize).unwrap();
            counts[index] += 1;
        }
    }
    assert!(
        counts.iter().all(|&count| count > 4),
        "missing subject or title: {counts:?}"
    );
    [0, 1].map(|i| sums[i].map(|value| value / counts[i]))
}

#[tokio::test(flavor = "multi_thread")]
async fn tracked_graphic_keeps_the_rendered_title_offset_and_undo_restores_the_shot() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let before = moving_subject();
    let core = Core::for_test(before.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let request = json!({
        "expected_revision":0, "source_clip":1, "graphic_clip":2,
        "center":[3500,5250], "box_size":[1800,1800], "step_frames":1
    });
    let response = invoke_capability(&client, "track_graphic", request.clone()).await;
    assert_eq!(response.is_error, Some(false), "{response:?}");
    let body = response.structured_content.unwrap();
    assert_eq!(body["held_frames"], json!([]));
    assert_eq!(query_document(&core), before);
    let commit = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"expected_revision":0, "plan_id":body["prepared_edit_plan"]["plan_id"]})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(commit.is_error, Some(false), "{commit:?}");
    let after = Arc::new(query_document(&core));
    assert_eq!(before.tracks[0], after.tracks[0]);
    let [start, placement] = centers(media.as_ref(), &Arc::new(before.clone()), 1);
    for frame in 1..8 {
        let [subject, title] = centers(media.as_ref(), &after, frame);
        for (axis, expected) in [96 + frame * 16, 90 + frame * 9 / 2]
            .into_iter()
            .enumerate()
        {
            assert!(subject[axis].abs_diff(expected) <= 2, "{frame} {subject:?}");
            let offset = title[axis] - subject[axis];
            assert!(
                offset.abs_diff(placement[axis] - start[axis]) <= 2,
                "{frame} {subject:?} {title:?}"
            );
        }
    }
    let stale = invoke_capability(&client, "track_graphic", request).await;
    assert_eq!(stale.is_error, Some(true));
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), before);
    client.cancel().await.unwrap();
}
