use super::{
    Arc, CallToolRequestParams, ClipId, Command, Core, Document, Duration, FfmpegMediaEngine,
    McpServer, StreamableHttpClientTransport, TimeCode, invoke_capability, json, mo2_solo_solid,
    mo2_solo_stack, mo3_commit, mo3_open_shot, query_document,
};
use kinewright_core::{CompositeId, LinkId};
use rmcp::ServiceExt as _;

/// Copy, paste into a shot, cut, and the refusals, over the real server.
#[tokio::test(flavor = "multi_thread")]
#[allow(
    clippy::too_many_lines,
    reason = "one session, where each step uses what the last one made"
)]
async fn an_agent_copies_cuts_and_pastes_clips_as_one_plan() {
    let mut original = mo2_solo_stack(
        Document {
            duration: TimeCode(12),
            ..Document::default()
        },
        vec![
            mo2_solo_solid(1, [200, 20, 20], 12),
            mo2_solo_solid(2, [20, 200, 20], 12),
            mo2_solo_solid(3, [20, 20, 200], 12),
        ],
    );
    for track in &mut original.tracks[..2] {
        track.clips[0].link = Some(LinkId(1));
    }
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let core = Core::for_test(original.clone()).unwrap();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let confirmations = server.confirmations();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let plan = async |arguments| invoke_capability(&client, "plan_paste_clips", arguments).await;
    let commit = async |body: &serde_json::Value| {
        let prepared = &body["prepared_edit_plan"];
        let arguments = json!({
            "plan_id": prepared["plan_id"], "expected_revision": prepared["expected_revision"]
        });
        let request = CallToolRequestParams::new("commit_edit_plan")
            .with_arguments(arguments.as_object().unwrap().clone());
        client.call_tool(request).await.unwrap()
    };

    // Two linked clips after clips 1 and 2.
    let prepared = plan(json!({"expected_revision": 0, "clips": [1, 2], "at": 30})).await;
    assert_eq!(prepared.is_error, Some(false), "{prepared:?}");
    assert_eq!(query_document(&core), original, "planning changes nothing");
    let body = prepared.structured_content.unwrap();
    assert_eq!(body["clips"], json!([4, 5]));
    assert_eq!(body["replaced_clips"], json!([]));
    assert_eq!(body["duration"], 12);
    assert_eq!(commit(&body).await.is_error, Some(false));
    let pasted = query_document(&core);
    for (copy, clip) in [(4, 1), (5, 2)] {
        let (copy, clip) = (
            pasted.clip(ClipId(copy)).unwrap(),
            pasted.clip(ClipId(clip)).unwrap(),
        );
        assert_eq!(copy.timeline_start, TimeCode(30));
        assert_eq!(copy.content, clip.content);
        assert_ne!(copy.link, clip.link);
        assert!(copy.link.is_some());
    }

    // Over the start of a copy, whose second half stays.
    let prepared = plan(json!({"expected_revision": 1, "clips": [1], "at": 24})).await;
    let body = prepared.structured_content.unwrap();
    assert_eq!(body["replaced_clips"], json!([]));
    assert_eq!(body["shortened_clips"], json!([4]));

    // Into a shot, which reports the clip it takes the place of.
    mo3_commit(
        &client,
        1,
        json!([{"op": "make_composite", "composite": 1, "name": "card", "clips": [3]}]),
    )
    .await;
    let prepared = plan(json!({
        "expected_revision": 2, "clips": [1], "at": 0, "to_composite": 1
    }))
    .await;
    let body = prepared.structured_content.unwrap();
    assert_eq!(body["composite"], 1);
    assert_eq!(body["replaced_clips"], json!([3]));
    let shown = query_document(&core).tracks[2].clips[0].id.0;
    let inside_itself = plan(json!({
        "expected_revision": 2, "clips": [shown], "at": 0, "to_composite": 1
    }))
    .await;
    assert_eq!(inside_itself.is_error, Some(true));
    let text = &inside_itself.content[0].as_text().unwrap().text;
    assert!(text.contains("contain itself"), "{text}");
    let prepared = plan(json!({
        "expected_revision": 2, "clips": [1], "at": 12, "to_composite": 1
    }))
    .await;
    let body = prepared.structured_content.unwrap();
    assert_eq!(commit(&body).await.is_error, Some(false));
    let shot = query_document(&core);
    assert_eq!(
        shot.composite(CompositeId(1)).unwrap().duration,
        TimeCode(24)
    );
    let (_, red) = mo3_open_shot(&client, json!({"composite": 1, "timecode": 15})).await;
    let red = red.unwrap();
    assert!(red[0] > 150 && red[1] < 90, "{red:?}");

    // A cut takes the originals away, so the person is asked.
    let before = query_document(&core);
    let prepared = plan(json!({
        "expected_revision": 3, "clips": [1, 2], "at": 60, "mode": "insert", "cut": true
    }))
    .await;
    let body = prepared.structured_content.unwrap();
    let approve = async {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            if let Some(request) = confirmations.pending_requests().into_iter().next() {
                assert!(confirmations.approve(request.id));
                return;
            }
            tokio::time::sleep(Duration::from_millis(2)).await;
        }
        panic!("no confirmation was asked for");
    };
    let (committed, ()) = tokio::join!(commit(&body), approve);
    assert_eq!(committed.is_error, Some(false), "{committed:?}");
    let after = query_document(&core);
    assert!(after.clip(ClipId(1)).is_none() && after.clip(ClipId(2)).is_none());
    let moved = ClipId(body["clips"][0].as_u64().unwrap());
    assert_eq!(after.clip(moved).unwrap().timeline_start, TimeCode(60));

    let stale = plan(json!({"expected_revision": 3, "clips": [4], "at": 0})).await;
    assert_eq!(stale.is_error, Some(true));
    let missing = plan(json!({"expected_revision": 4, "clips": [99], "at": 0})).await;
    assert_eq!(missing.is_error, Some(true));

    let _ = core.request(Command::Undo).unwrap();
    assert_eq!(query_document(&core), before, "one undo puts the cut back");

    client.cancel().await.unwrap();
    server.shutdown();
}
