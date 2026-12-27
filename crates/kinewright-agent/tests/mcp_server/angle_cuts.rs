use super::*;

/// Two cameras and a recorder, synced, with the first camera and the sound on
/// the timeline. The second camera starts 40 frames late and runs at 25 fps.
fn synced_cameras() -> Document {
    use kinewright_core::{MediaCatalog, SyncGroup, SyncGroupId, SyncGroupMember};

    let fps = Rational::new(30, 1).unwrap();
    let asset = |id: u64, kind, fps, frames| MediaAsset {
        remote_locator: None,
        id: AssetId(id),
        path: format!("synced-{id}.mp4").into(),
        name: format!("synced-{id}.mp4"),
        duration: TimeCode(frames),
        fps,
        kind,
        resolution: Some((320, 180)),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::unknown(),
        color_description: kinewright_core::ColorDescription::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    let member = |id, offset, name: &str| SyncGroupMember {
        asset: AssetId(id),
        offset: TimeCode(offset),
        angle_name: name.into(),
    };
    let mut document = Document {
        fps,
        media_pool: vec![
            asset(1, MediaKind::AudioVideo, fps, 600),
            asset(2, MediaKind::AudioVideo, Rational::new(25, 1).unwrap(), 400),
            asset(3, MediaKind::Audio, fps, 600),
        ],
        catalog: MediaCatalog {
            sync_groups: vec![SyncGroup {
                id: SyncGroupId(1),
                name: "Interview".into(),
                members: vec![
                    member(1, 0, "Wide"),
                    member(2, 40, "Close"),
                    member(3, 0, "Recorder"),
                ],
            }],
            ..MediaCatalog::default()
        },
        ..Document::default()
    };
    let placed = kinewright_core::place_synced_set(
        &document,
        SyncGroupId(1),
        AssetId(1),
        AssetId(3),
        TimeCode::ZERO,
    )
    .unwrap();
    kinewright_core::apply_batch(&mut document, &placed).unwrap();
    document
}

#[tokio::test(flavor = "multi_thread")]
async fn angle_cuts_are_one_reviewed_plan_that_leaves_the_sound_alone() {
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(synced_cameras()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let original = query_document(&core);
    let request = |cuts| json!({"expected_revision":0,"cuts":cuts});

    let gap = json!([{"at":100,"angle":"Close"},{"at":20,"angle":"2"}]);
    let refused = invoke_capability(&client, "plan_angle_cuts", request(gap)).await;
    assert_eq!(refused.is_error, Some(true), "{refused:?}");
    let reason = refused.content[0].as_text().unwrap().text.clone();
    assert!(
        reason.contains("cuts[1]") && reason.contains("no picture"),
        "{reason}"
    );

    let cuts = json!([
        {"at":100,"angle":"Close"}, {"at":220,"angle":"1"},
        {"at":300,"angle":"close"}, {"at":350,"angle":"Wide","whole_shot":true},
        {"at":400,"angle":"Wide"}
    ]);
    let args = request(cuts);
    let prepared = invoke_capability(&client, "plan_angle_cuts", args.clone()).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert_eq!(query_document(&core), original, "planning changes nothing");
    let body = prepared.structured_content.unwrap();
    assert_eq!(body["switches"].as_array().unwrap().len(), 4, "{body}");
    assert_eq!(body["switches"][0]["start"], 100);
    assert_eq!(body["switches"][0]["source_in"], 50);
    assert_eq!(body["already_showing"], json!([4]));
    au5_commit_prepared(&client, &body).await;

    let after = query_document(&core);
    let sound = |document: &Document| {
        let track = document
            .tracks
            .iter()
            .find(|track| track.kind == TrackKind::Audio);
        track.unwrap().clone()
    };
    assert_eq!(sound(&after), sound(&original));
    let pictures = after
        .tracks
        .iter()
        .find(|track| track.kind == TrackKind::Video);
    let shots: Vec<_> = pictures
        .unwrap()
        .clips
        .iter()
        .map(|clip| {
            (
                clip.asset.0,
                clip.timeline_start.0,
                clip.source_range.start.0,
            )
        })
        .collect();
    assert_eq!(
        shots[..3],
        [(1, 0, 0), (2, 100, 50), (1, 220, 220)],
        "{shots:?}"
    );
    let stale = invoke_capability(&client, "plan_angle_cuts", args).await;
    assert_eq!(stale.is_error, Some(true));
    core.request(Command::Undo).unwrap();
    assert_eq!(
        query_document(&core),
        original,
        "one undo takes it all back"
    );

    client.cancel().await.unwrap();
    server.shutdown();
}
