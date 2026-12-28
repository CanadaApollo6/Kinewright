//! Which shot a frame near a cut belongs to, through the real server and renderer.

use super::{
    Analysis, Arc, BASE64, ClipId, Core, Document, FfmpegMediaEngine, GeneratedMedia,
    MANAGED_BT709_ENCODE_ARGUMENTS, McpServer, StreamableHttpClientTransport, TimeCode,
    invoke_capability, json, query_document, single_clip_document,
};
use base64::Engine as _;
use rmcp::ServiceExt as _;
use serde_json::Value;
use std::ops::Range;

/// The recording is black before frame 30 and white from it.
const WHITE: Range<i64> = 40..60;
/// White, one black frame at 20, then white from another shot at 21.
const SHORT_SHOT: [Range<i64>; 3] = [WHITE, 10..11, 45..84];
/// The same pictures, but the jump at 21 is inside the second shot.
const JUMP_INSIDE_SHOT: [Range<i64>; 2] = [WHITE, 29..69];
const ORDINARY_CUT: [Range<i64>; 2] = [WHITE, 0..29];

struct Fixture {
    _recording: GeneratedMedia,
    media: Arc<kinewright_media::SessionMedia>,
    document: Document,
}

/// Butt the source ranges together as clips 1, 2, ... on track 1.
fn fixture(shots: &[Range<i64>]) -> Fixture {
    let picture =
        "color=black:s=160x90:r=30:d=3,drawbox=color=white:t=fill:enable='gte(n,30)'".to_owned();
    let mut args = vec!["-f", "lavfi", "-i", &picture];
    args.extend(MANAGED_BT709_ENCODE_ARGUMENTS);
    let recording = GeneratedMedia::ffmpeg("cut-neighborhoods", &args, "mp4");
    let media = Arc::new(FfmpegMediaEngine::legacy_fixture().unwrap());
    let asset = media.probe(recording.path()).unwrap();
    assert_eq!((asset.fps.numerator(), asset.fps.denominator()), (30, 1));
    assert_eq!(asset.duration, TimeCode(90));
    let mut document = single_clip_document(asset);
    let clip = document.tracks[0].clips.remove(0);
    let mut at = 0;
    for (id, shot) in (1..).zip(shots) {
        let mut clip = clip.clone();
        clip.id = ClipId(id);
        clip.timeline_start = TimeCode(at);
        clip.source_range = TimeCode(shot.start)..TimeCode(shot.end);
        document.tracks[0].clips.push(clip);
        at += shot.end - shot.start;
    }
    document.duration = TimeCode(at);
    Fixture {
        _recording: recording,
        media,
        document,
    }
}

/// The project frames each clip covers, by clip ID.
fn placed(document: &Document) -> Vec<(u64, Range<i64>)> {
    let clips = document.tracks[0].clips.iter();
    clips
        .map(|clip| {
            let start = clip.timeline_start.0;
            let length = document.clip_duration(clip).unwrap().0;
            (clip.id.0, start..start + length)
        })
        .collect()
}

/// Inspect one cut with the default threshold and check the parts that hold
/// for every case.
async fn inspect(
    fixture: &Fixture,
    cut_index: usize,
    before: i64,
    after: i64,
) -> (Value, image::GrayImage) {
    let core = Core::for_test(fixture.document.clone()).unwrap();
    let media = fixture.media.clone();
    let server = McpServer::start(core.clone(), media.clone(), media).unwrap();
    let client =
        ().serve(StreamableHttpClientTransport::from_uri(server.endpoint()))
            .await
            .unwrap();
    let original = query_document(&core);
    let reply = invoke_capability(
        &client,
        "get_cut_neighborhoods",
        json!({
            "track_id": 1, "cut_offset": cut_index, "cut_count": 1,
            "frames_before": before, "frames_after": after,
        }),
    )
    .await;
    assert_eq!(reply.is_error, Some(false), "{reply:?}");
    let image = reply
        .content
        .iter()
        .find_map(|block| block.as_image())
        .unwrap();
    assert_eq!(image.mime_type, "image/png");
    let pixels = image::load_from_memory(&BASE64.decode(&image.data).unwrap())
        .unwrap()
        .into_luma8();
    assert_eq!(query_document(&core), original);
    client.cancel().await.unwrap();
    server.shutdown();

    let body = reply.structured_content.unwrap();
    let shots = placed(&fixture.document);
    let (outgoing, incoming) = (&shots[cut_index], &shots[cut_index + 1]);
    assert_eq!(body["timeline_revision"], 0);
    assert_eq!(body["total_cut_count"], shots.len() - 1);
    assert_eq!(body["returned_cut_count"], 1);
    let cut = &body["cuts"][0];
    assert_eq!(cut["project_frame"], incoming.1.start);
    assert_eq!(cut["outgoing_clip_id"], outgoing.0);
    assert_eq!(cut["incoming_clip_id"], incoming.0);
    // The frames on either side of the cut are there, and the cut is visible.
    let sides = labelled_frames(&body);
    assert!(
        sides.contains(&("outgoing", incoming.1.start - 1)),
        "{body}"
    );
    assert!(sides.contains(&("incoming", incoming.1.start)), "{body}");
    let across = change(&body, -1);
    assert!(across > threshold(&body), "{body}");
    (body, pixels)
}

fn threshold(body: &Value) -> i64 {
    body["maximum_secondary_change_basis_points"]
        .as_i64()
        .unwrap()
}

/// How much the picture changes from this offset to the next frame.
fn change(body: &Value, from_offset: i64) -> i64 {
    let changes = body["cuts"][0]["adjacent_changes"].as_array().unwrap();
    let step = changes
        .iter()
        .find(|step| step["from_offset"] == from_offset);
    step.unwrap()["change_basis_points"].as_i64().unwrap()
}

fn labelled_frames(body: &Value) -> Vec<(&str, i64)> {
    let cells = body["cells"].as_array().unwrap().iter();
    cells
        .map(|cell| {
            (
                cell["side"].as_str().unwrap(),
                cell["project_frame"].as_i64().unwrap(),
            )
        })
        .collect()
}

/// Project frames where the reply suspects a jump inside the incoming shot.
fn suspected_jumps(body: &Value) -> Vec<i64> {
    let issues = body["issues"].as_array().unwrap().iter();
    issues
        .filter(|issue| issue["kind"] == "suspected_internal_cut_after_in_point")
        .map(|issue| issue["cut_frame"].as_i64().unwrap() + issue["to_offset"].as_i64().unwrap())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_cut_after_a_one_frame_shot_is_not_a_jump_inside_it() {
    let fixture = fixture(&SHORT_SHOT);
    assert_eq!(
        placed(&fixture.document),
        [(1, 0..20), (2, 20..21), (3, 21..60)]
    );
    let (body, sheet) = inspect(&fixture, 0, 1, 3).await;
    assert_eq!(sheet.dimensions(), (324, 90));
    assert!(sheet.get_pixel(80, 45).0[0] > 200);
    assert!(sheet.get_pixel(244, 45).0[0] < 40);
    assert_eq!(labelled_frames(&body), [("outgoing", 19), ("incoming", 20)]);
    assert!(suspected_jumps(&body).is_empty(), "{body}");
    assert_eq!(body["clean"], false);
    assert_eq!(body["complete"], false);
    assert_eq!(body["issue_count"], 0);
    assert_eq!(body["next_cut_offset"], 1);
    assert_eq!(
        body["cuts"][0]["adjacent_changes"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_two_frame_source_at_double_speed_only_supplies_one_incoming_frame() {
    let mut fixture = fixture(&SHORT_SHOT);
    let middle = &mut fixture.document.tracks[0].clips[1];
    middle.source_range.end = TimeCode(12);
    middle.speed_percent = 200;
    assert_eq!(placed(&fixture.document)[1], (2, 20..21));
    let (body, _) = inspect(&fixture, 0, 1, 3).await;
    assert_eq!(labelled_frames(&body), [("outgoing", 19), ("incoming", 20)]);
    assert_eq!(body["complete"], false);
    assert_eq!(body["issue_count"], 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn frames_before_a_one_frame_outgoing_shot_are_not_labelled_as_that_shot() {
    let fixture = fixture(&SHORT_SHOT);
    let (body, sheet) = inspect(&fixture, 1, 3, 3).await;
    assert!(suspected_jumps(&body).is_empty(), "{body}");
    assert_eq!(sheet.dimensions(), (652, 90));
    assert!(sheet.get_pixel(80, 45).0[0] < 40);
    assert!(sheet.get_pixel(244, 45).0[0] > 200);
    assert_eq!(
        labelled_frames(&body),
        [
            ("outgoing", 20),
            ("incoming", 21),
            ("incoming", 22),
            ("incoming", 23)
        ]
    );
    assert_eq!(body["cuts"][0]["outgoing_frames"], 1);
    assert_eq!(body["cuts"][0]["incoming_frames"], 3);
    assert_eq!(body["complete"], false);
    assert_eq!(body["next_cut_offset"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_jump_inside_a_longer_shot_is_still_suspected() {
    let short = fixture(&SHORT_SHOT);
    let long = fixture(&JUMP_INSIDE_SHOT);
    assert_eq!(placed(&long.document), [(1, 0..20), (2, 20..60)]);
    let picture = |fixture: &Fixture, frame| {
        let document = Arc::new(fixture.document.clone());
        let image = fixture
            .media
            .thumbnail_for_document(document, TimeCode(frame), 160);
        image.unwrap().pixels
    };
    for frame in 17..24 {
        let pixels = picture(&long, frame);
        assert!(pixels == picture(&short, frame), "frame {frame} differs");
        let white = pixels[0] > 200;
        assert_eq!(white, frame != 20, "frame {frame}");
    }

    let (body, _) = inspect(&long, 0, 1, 3).await;
    assert_eq!(suspected_jumps(&body), [21], "{body}");
    assert!(change(&body, 0) > threshold(&body), "{body}");
    assert_eq!(body["clean"], false);
    assert_eq!(body["complete"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_ordinary_cut_between_different_shots_is_clean() {
    let fixture = fixture(&ORDINARY_CUT);
    assert_eq!(placed(&fixture.document), [(1, 0..20), (2, 20..49)]);
    let (body, _) = inspect(&fixture, 0, 3, 3).await;
    assert!(suspected_jumps(&body).is_empty(), "{body}");
    assert_eq!(body["clean"], true, "{body}");
    assert_eq!(body["complete"], true);
    assert_eq!(
        labelled_frames(&body),
        [
            ("outgoing", 17),
            ("outgoing", 18),
            ("outgoing", 19),
            ("incoming", 20),
            ("incoming", 21),
            ("incoming", 22),
        ]
    );
}
