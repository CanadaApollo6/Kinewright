use super::{
    Analysis, Arc, CallToolRequestParams, ClipId, Command, Core, Document, FfmpegMediaEngine,
    McpServer, StreamableHttpClientTransport, TimeCode, Track, TrackId, TrackKind,
    invoke_capability, json, query_document,
};
use kinewright_core::{ClipContent, Operation, SolidColor, Title, TitlePosition, apply_batch};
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

#[tokio::test(flavor = "multi_thread")]
async fn a_rendered_subject_that_leaves_and_returns_elsewhere_is_reported_and_followed() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut before = moving_subject();
    before.tracks[0].clips[0].source_range.end = TimeCode(18);
    before.tracks[1].clips[0].source_range.end = TimeCode(16);
    before.duration = TimeCode(18);
    before.tracks[0].clips[0].effects[0].keyframes = serde_json::from_value(json!({
        "x_basis_points":{"keyframes":[
            {"at":0,"value":-2000,"interpolation":"linear"},
            {"at":3,"value":-1700,"interpolation":"hold"},
            {"at":4,"value":-9000,"interpolation":"hold"},
            {"at":8,"value":1500,"interpolation":"linear"},
            {"at":17,"value":2400,"interpolation":"linear"}
        ]},
        "y_basis_points":{"keyframes":[
            {"at":0,"value":0,"interpolation":"hold"},
            {"at":8,"value":2000,"interpolation":"linear"}
        ]}
    }))
    .unwrap();
    let core = Core::for_test(before.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let response = invoke_capability(
        &client,
        "track_graphic",
        json!({
            "expected_revision":0, "source_clip":1, "graphic_clip":2,
            "center":[3100,5000], "box_size":[1800,1800], "step_frames":1
        }),
    )
    .await;
    assert_eq!(response.is_error, Some(false), "{response:?}");
    let body = response.structured_content.unwrap();
    assert_eq!(body["held_frames"], json!([4, 5, 6, 7]));
    assert_eq!(body["recovered_frames"], json!([8]));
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
    let [start, placement] = centers(media.as_ref(), &Arc::new(before.clone()), 1);
    let after = Arc::new(query_document(&core));
    for frame in 8..17 {
        let [subject, title] = centers(media.as_ref(), &after, frame);
        for axis in 0..2 {
            let offset = title[axis] - subject[axis];
            assert!(
                offset.abs_diff(placement[axis] - start[axis]) <= 2,
                "{frame} {subject:?} {title:?}"
            );
        }
    }
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), before);
    client.cancel().await.unwrap();
}

struct TitleGeometry {
    offset: [f64; 2],
    radius: f64,
    angle: f64,
}

fn title_geometry(media: &dyn Analysis, doc: &Arc<Document>, frame: i64) -> TitleGeometry {
    let image = media
        .thumbnail_for_document(Arc::clone(doc), TimeCode(frame), 320)
        .unwrap();
    let mut total = 0.0;
    let (mut x, mut y, mut xx, mut xy, mut yy) = (0.0, 0.0, 0.0, 0.0, 0.0);
    for (i, pixel) in image.pixels.as_chunks::<4>().0.iter().enumerate() {
        let weight = f64::from(pixel[0]);
        if weight == 0.0 {
            continue;
        }
        let index = u32::try_from(i).unwrap();
        let u = f64::from(index % image.width) + 0.5;
        let v = f64::from(index / image.width) + 0.5;
        total += weight;
        x += weight * u;
        y += weight * v;
        xx += weight * u * u;
        xy += weight * u * v;
        yy += weight * v * v;
    }
    assert!(total > 1000.0, "missing title at {frame}");
    x /= total;
    y /= total;
    xx = xx / total - x * x;
    yy = yy / total - y * y;
    xy = xy / total - x * y;
    TitleGeometry {
        offset: [x - 320.0 * 0.38, y - 180.0 * 0.42],
        radius: (xx + yy).sqrt(),
        angle: 0.5 * (2.0 * xy).atan2(xx - yy).to_degrees(),
    }
}

fn spinning_subject() -> Document {
    let mut doc = moving_subject();
    doc.tracks[0].clips[0].effects[0] = serde_json::from_value(json!({
        "id":1, "name":"transform", "parameters":{"x_percent":-12,"y_percent":-8},
        "keyframes":{
            "scale_percent":{"keyframes":[
                {"at":1,"value":15,"interpolation":"linear"},
                {"at":7,"value":21,"interpolation":"linear"}
            ]},
            "rotation_centidegrees":{"keyframes":[
                {"at":1,"value":0,"interpolation":"linear"},
                {"at":7,"value":4200,"interpolation":"linear"}
            ]}
        }
    }))
    .unwrap();
    let graphic = &mut doc.tracks[1].clips[0];
    let ClipContent::Title(title) = &mut graphic.content else {
        unreachable!()
    };
    title.position = TitlePosition::Center;
    title.text = "HHHH".into();
    title.font_size_token = 2;
    graphic.effects.push(
        serde_json::from_value(json!({
            "id":2,"name":"transform","parameters":{
                "scale_percent":115,"scale_fine_hundredths":9000,"rotation_centidegrees":-1200,
                "anchor_x_basis_points":4300,"anchor_y_basis_points":6000,
                "x_percent":7,"y_basis_points":-600
            }
        }))
        .unwrap(),
    );
    doc
}

#[tokio::test(flavor = "multi_thread")]
async fn zoom_and_turn_orbit_the_rendered_graphic_around_the_selected_feature() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let doc = spinning_subject();
    let core = Core::for_test(doc.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media.clone()).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let reply = invoke_capability(
        &client,
        "track_graphic",
        json!({
            "expected_revision":0,"source_clip":1,"graphic_clip":2,
            "center":[3800,4200],"box_size":[2100,2400],"step_frames":1,
            "motion":"position_scale_rotation"
        }),
    )
    .await;
    assert_eq!(reply.is_error, Some(false), "{reply:?}");
    let body = reply.structured_content.unwrap();
    assert_eq!(body["held_frames"], json!([]), "{body}");
    assert_eq!(query_document(&core), doc);
    let commit = client
        .call_tool(
            CallToolRequestParams::new("commit_edit_plan").with_arguments(
                json!({"expected_revision":0,"plan_id":body["prepared_edit_plan"]["plan_id"]})
                    .as_object()
                    .unwrap()
                    .clone(),
            ),
        )
        .await
        .unwrap();
    assert_eq!(commit.is_error, Some(false), "{commit:?}");
    let after = Arc::new(query_document(&core));
    let before = Arc::new(doc.clone());
    let initial = title_geometry(media.as_ref(), &before, 1);
    let render = |doc: &Arc<Document>| {
        media
            .thumbnail_for_document(Arc::clone(doc), TimeCode(1), 320)
            .unwrap()
            .pixels
    };
    assert_eq!(render(&before), render(&after));
    assert_eq!(after.tracks[1].clips[0].effects[0].keyframes.len(), 4);
    for f in 1..=7_i32 {
        let measured = title_geometry(media.as_ref(), &after, i64::from(f));
        let scale = 1.0 + f64::from(f - 1) / 15.0;
        let angle = f64::from((f - 1) * 7);
        let (sin, cos) = angle.to_radians().sin_cos();
        let [x, y] = initial.offset;
        let expected = [cos * x - sin * y, sin * x + cos * y];
        for (actual, reference) in measured.offset.into_iter().zip(expected) {
            assert!(
                (actual - scale * reference).abs() <= 2.0,
                "frame {f}, offset {actual}, expected {}, {body}",
                scale * reference
            );
        }
        let zoom = measured.radius / initial.radius;
        let turn = measured.angle - initial.angle;
        assert!(
            (zoom - scale).abs() < 0.04,
            "frame {f} measured {zoom}, expected {scale}"
        );
        assert!(
            (turn - angle).abs() < 1.5,
            "frame {f} measured {turn}, expected {angle}"
        );
    }
    core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), doc);
    core.request(Command::Redo).unwrap();
    assert_eq!(&query_document(&core), after.as_ref());
    client.cancel().await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn reusable_track_edits_only_commit_reviewed_plans_and_never_accept_raw_records() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let mut before = moving_subject();
    let mut layer = before.tracks[1].clone();
    layer.id = TrackId(3);
    layer.clips[0].id = ClipId(3);
    layer.clips[0].effects.clear();
    before.tracks.push(layer);
    let core = Core::for_test(before.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let save = json!({"action":"save","name":"Marker","tracking":{
        "expected_revision":0,"source_clip":1,"graphic_clip":2,"center":[3500,5250],"box_size":[1800,1800],"step_frames":1
    }});
    let attach = json!({"action":"attach","name":"Marker","expected_revision":1,"clip":3,"target":{"kind":"graphic","motion":"position"}});
    let correct = json!({"action":"correct","name":"Marker","expected_revision":2,"corrections":[{"frame":4,"center":[4900,5200]}]});
    let stale = correct.clone();
    for (revision, args) in [save, attach, correct].into_iter().enumerate() {
        let original = query_document(&core);
        let result = invoke_capability(&client, "motion_track", args).await;
        assert_eq!(result.is_error, Some(false), "{result:?}");
        assert_eq!(query_document(&core), original);
        let body = result.structured_content.unwrap();
        assert_eq!(
            body["followers"].as_array().unwrap().len(),
            (revision + 1).min(2)
        );
        let request =
            json!({"expected_revision":revision,"plan_id":body["prepared_edit_plan"]["plan_id"]});
        let commit = client
            .call_tool(
                CallToolRequestParams::new("commit_edit_plan")
                    .with_arguments(request.as_object().unwrap().clone()),
            )
            .await
            .unwrap();
        assert_eq!(commit.is_error, Some(false), "{commit:?}");
    }
    let edited = query_document(&core);
    let list = invoke_capability(&client, "motion_track", json!({"action":"list"}))
        .await
        .structured_content
        .unwrap();
    assert_eq!(list["tracks"][0]["name"], "Marker");
    let inspect = invoke_capability(
        &client,
        "motion_track",
        json!({"action":"inspect","name":"Marker"}),
    )
    .await
    .structured_content
    .unwrap();
    assert_eq!(inspect["followers"][1]["current"], true);
    assert_eq!(inspect["corrections"][0]["frame"], 4);
    assert_eq!(
        invoke_capability(&client, "motion_track", stale)
            .await
            .is_error,
        Some(true)
    );
    for raw in [
        json!({"op":"set_motion_track","name":"Marker","track":null}),
        json!({"InComposite":{"composite":1,"operation":{"SetMotionTrack":{"name":"Marker","track":null}}}}),
    ] {
        let refused = super::prepare_plan(&client, 3, json!([raw])).await;
        assert_eq!(refused.is_error, Some(true), "{refused:?}");
        assert!(
            refused.content[0]
                .as_text()
                .unwrap()
                .text
                .contains("motion_track"),
            "{refused:?}"
        );
    }
    assert_eq!(query_document(&core), edited);
    core.request(Command::Undo).unwrap();
    let undone = query_document(&core);
    assert!(undone.motion_tracks["Marker"].corrections.is_empty());
    for id in [2, 3] {
        assert_ne!(
            undone.clip(ClipId(id)).unwrap().effects,
            edited.clip(ClipId(id)).unwrap().effects
        );
    }
    client.cancel().await.unwrap();
}

#[test]
fn saved_path_centres_the_rendered_mask_and_colour_window_on_a_transformed_layer() {
    use kinewright_agent::tracked_graphics::{
        self, TrackGraphicArgs,
        shared::{self, Target},
    };
    use kinewright_core::{EffectId, TimelineRevision};
    let media = FfmpegMediaEngine::legacy_fixture().unwrap();
    let mut doc = moving_subject();
    let args: TrackGraphicArgs = serde_json::from_value(json!({
        "expected_revision":0,"source_clip":1,"graphic_clip":2,
        "center":[3500,5250],"box_size":[1800,1800],"step_frames":1
    }))
    .unwrap();
    let plan = tracked_graphics::plan(
        &doc,
        TimelineRevision(0),
        &media,
        &args,
        &tracked_graphics::TrackingProgress::default(),
    )
    .unwrap();
    let save = shared::save(&doc, TimelineRevision(0), "Marker", &args, &plan).unwrap();
    apply_batch(&mut doc, &save).unwrap();
    let mut layer = doc.tracks[0].clone();
    layer.id = TrackId(3);
    let over = &mut layer.clips[0];
    over.id = ClipId(3);
    over.content = ClipContent::Solid(SolidColor { r: 100, g: 0, b: 0 });
    over.effects = vec![serde_json::from_value(json!({
        "id":5, "name":"transform","parameters":{"x_basis_points":500,"scale_percent":80,"rotation_centidegrees":1500}
    })).unwrap()];
    doc.tracks.push(layer);
    for (target, node, threshold) in [
        (
            Target::Mask {
                effect: EffectId(6),
            },
            json!({"id":6,"name":"mask","parameters":{"width_percent":12,"height_percent":12}}),
            60,
        ),
        (
            Target::MatteWindow {
                effect: EffectId(6),
                window: 0,
            },
            json!({"id":6,"name":"primary_correction","parameters":{
                "matte_enabled":1,"matte_window_count":1,"matte_window0_half_width_basis_points":600,
                "matte_window0_half_height_basis_points":600,"exposure_milli_stops":3000
            }}),
            160,
        ),
    ] {
        let mut candidate = doc.clone();
        Operation::AddEffect {
            clip: ClipId(3),
            effect: serde_json::from_value(node).unwrap(),
        }
        .apply(&mut candidate)
        .unwrap();
        let ops = shared::attach(&candidate, "Marker", ClipId(3), target, false).unwrap();
        apply_batch(&mut candidate, &ops).unwrap();
        let document = Arc::new(candidate);
        for at in [1, 4, 7] {
            let frame = media
                .thumbnail_for_document(Arc::clone(&document), TimeCode(at), 320)
                .unwrap();
            let mut count = 0_i64;
            let mut sum = [0_i64; 2];
            for (index, pixel) in frame.pixels.as_chunks::<4>().0.iter().enumerate() {
                if pixel[0] > threshold && pixel[1] < 50 && pixel[2] < 50 {
                    let i = i64::try_from(index).unwrap();
                    count += 1;
                    sum[0] += i % i64::from(frame.width);
                    sum[1] += i / i64::from(frame.width);
                }
            }
            assert!(count > 40, "{target:?} missing on frame {at}");
            let centre = sum.map(|v| v / count);
            assert!(
                centre[0].abs_diff(96 + at * 16) <= 3 && centre[1].abs_diff(90 + at * 9 / 2) <= 3,
                "{target:?} frame {at}: {centre:?}, {count} pixels"
            );
        }
    }
}
