use super::super::{landmarks, source_document};
use kinewright_core::{
    AssetId, ClipId, Document, MediaAsset, MediaKind, Rational, TimeCode, TrackId, Transition,
};
use serde_json::{Value, json};
use std::sync::Arc;

fn cut(source_rate: u32, project_rate: u32, left_end: i64, right_in: i64) -> Document {
    let asset = MediaAsset {
        id: AssetId(1),
        name: "Wide".into(),
        path: "wide.mp4".into(),
        remote_locator: None,
        fps: Rational::new(source_rate, 1).unwrap(),
        duration: TimeCode(500),
        resolution: Some((320, 180)),
        kind: MediaKind::Video,
        color_description: kinewright_core::ColorDescription::default(),
        source_fingerprint: kinewright_core::MediaSourceFingerprint::default(),
        hdr_source_metadata: Vec::new(),
        assumed_from: None,
    };
    let pool = Document {
        media_pool: vec![asset],
        ..Document::default()
    };
    let mut doc = Arc::unwrap_or_clone(source_document(
        &pool,
        &pool.media_pool[0],
        TimeCode(0)..TimeCode(left_end),
        TimeCode(0),
    ));
    doc.fps = Rational::new(project_rate, 1).unwrap();
    let mut right = doc.tracks[0].clips[0].clone();
    right.timeline_start = doc.clip_duration(&right).unwrap();
    right.id = ClipId(2);
    right.source_range = TimeCode(right_in)..TimeCode(right_in + 60);
    doc.duration = TimeCode(right.timeline_start.0 + doc.clip_duration(&right).unwrap().0);
    doc.tracks[0].clips.push(right);
    doc
}

fn review(doc: &Document, start: i64, end: i64) -> (Vec<Value>, Value) {
    let frames = (start..end).map(TimeCode).collect::<Vec<_>>();
    let (marks, joins) = landmarks(doc, &frames, false, true).unwrap();
    (marks, joins.unwrap_or_default())
}

#[test]
fn a_punch_in_names_the_frames_both_placements_show() {
    let doc = cut(25, 25, 120, 118);
    let (marks, result) = review(&doc, 116, 124);
    let change = &result["joins"][0];
    assert_eq!(marks[3]["layers"][0]["source_frame"], 119);
    assert_eq!(marks[4]["layers"][0]["source_frame"], 118);
    assert_eq!(change["step_back_frames"], 2);
    assert_eq!(change["clock"]["basis"], "recording");
    assert_eq!(change["shared_source_frames"], json!([118, 119]));
    assert_eq!(
        change["compare"],
        json!({
            "first":{"start":118,"end":120},"again":{"start":120,"end":122}
        })
    );
    let (_, at_cut) = review(&doc, 120, 124);
    let boundary = &at_cut["joins"][0];
    assert_eq!(boundary["outgoing"]["source_frame"], 119);
    assert_eq!(boundary["outgoing_reviewed"], false);
    assert!(boundary["compare"].is_null());
    assert_eq!(review(&doc, 121, 124).1["joins"], json!([]));
}

#[test]
fn a_shared_source_range_can_have_no_shared_picture() {
    let doc = cut(60, 24, 5, 3);
    let (marks, result) = review(&doc, 0, 5);
    let frames = marks
        .iter()
        .map(|m| &m["layers"][0]["source_frame"])
        .collect::<Vec<_>>();
    assert_eq!(json!(frames), json!([0, 2, 3, 5, 8]));
    let join = &result["joins"][0];
    assert_eq!(join["clock"]["rate_conversion"], true);
    assert_eq!(join["shared_source_frames"], json!([]));
    let (marks, result) = review(&cut(24, 30, 4, 4), 0, 9);
    assert_eq!(
        marks[0]["layers"][0]["source_frame"],
        marks[1]["layers"][0]["source_frame"]
    );
    assert_eq!(result["joins"][0]["step_back_frames"], 0);
    assert_eq!(result["joins"][0]["shared_source_frames"], json!([]));
}

#[test]
fn a_one_frame_outgoing_shot_only_supplies_one_comparison() {
    let mut doc = cut(24, 24, 20, 10);
    let left = &mut doc.tracks[0].clips[0];
    left.timeline_start = TimeCode(19);
    left.source_range.start = TimeCode(19);
    let (_, result) = review(&doc, 16, 32);
    assert_eq!(result["joins"][0]["limitation"], "gap_or_disabled");
    assert_eq!(
        result["joins"][1]["compare"],
        json!({
            "first":{"start":19,"end":20},"again":{"start":29,"end":30}
        })
    );
    assert!(review(&doc, 19, 29).1["joins"][0]["compare"].is_null());
}

#[test]
fn a_layer_change_is_not_a_replacement_shot() {
    let mut doc = cut(24, 24, 20, 10);
    let mut top = doc.tracks[0].clone();
    top.id = TrackId(2);
    top.clips.remove(0);
    top.clips[0].id = ClipId(3);
    top.clips[0].timeline_start = TimeCode(18);
    doc.tracks.push(top);
    let (_, result) = review(&doc, 16, 25);
    let joins = result["joins"].as_array().unwrap();
    assert_eq!(joins.len(), 2);
    assert_eq!(joins[0]["cut"], 18);
    assert_eq!(joins[1]["cut"], 20);
    for join in joins {
        assert_eq!(join["limitation"], "layered");
        assert!(join.get("step_back_frames").is_none());
    }
}

#[test]
fn a_finished_fade_from_white_does_not_hide_a_later_cut() {
    let mut doc = cut(24, 24, 20, 18);
    let fade = Transition {
        name: "fade_from_white".into(),
        duration: TimeCode(4),
    };
    doc.tracks[0].clips[0].transition_in = Some(fade.clone());
    let (_, result) = review(&doc, 16, 25);
    assert_eq!(result["joins"][0]["step_back_frames"], 2, "{result}");
    assert_eq!(result["joins"][0]["shared_source_frames"], json!([18, 19]));
    doc.tracks[0].clips[1].transition_in = Some(fade);
    let (_, active) = review(&doc, 16, 25);
    assert_eq!(active["joins"][0]["limitation"], "transition");
}

#[test]
fn transitions_retiming_and_disabled_clips_do_not_get_a_clock() {
    let mut doc = cut(24, 24, 20, 10);
    doc.tracks[0].clips[1].transition_in = Some(Transition {
        name: "crossfade".into(),
        duration: TimeCode(4),
    });
    let transition = review(&doc, 16, 25).1;
    assert_eq!(transition["joins"][0]["limitation"], "transition");
    doc.tracks[0].clips[1].transition_in = None;
    doc.tracks[0].clips[1].speed_percent = 200;
    let retimed = review(&doc, 16, 25).1;
    assert_eq!(retimed["joins"][0]["limitation"], "unsupported_timing");
    assert_eq!(retimed["joins"][0]["incoming"]["source_frame"], 10);
    doc.tracks[0].clips[1].enabled = false;
    let blank = review(&doc, 16, 25).1;
    assert_eq!(blank["joins"][0]["limitation"], "gap_or_disabled");
    for result in [transition, retimed, blank] {
        assert!(result["joins"][0].get("step_back_frames").is_none());
    }
}

#[test]
fn a_skip_or_an_unrelated_recording_does_not_suggest_a_replay() {
    let mut doc = cut(24, 24, 20, 25);
    let skip = review(&doc, 16, 25).1;
    assert_eq!(skip["joins"][0]["step_back_frames"], -5);
    assert_eq!(skip["joins"][0]["compare"], Value::Null);
    let mut camera = doc.media_pool[0].clone();
    camera.id = AssetId(2);
    camera.path = "close.mp4".into();
    doc.tracks[0].clips[1].asset = camera.id;
    doc.media_pool.push(camera);
    let unsynced = review(&doc, 16, 25).1;
    let join = &unsynced["joins"][0];
    assert_eq!(join["limitation"], "no_shared_sync");
    assert_eq!(join["incoming"]["asset_id"], 2);
    assert!(join.get("step_back_frames").is_none());
}

#[test]
fn a_dense_sequence_reports_truncation_without_changing_the_landmarks() {
    let mut doc = cut(24, 24, 1, 0);
    let track = &mut doc.tracks[0];
    let mut one = track.clips[0].clone();
    track.clips = (0..20)
        .map(|i| {
            one.id = ClipId(i + 1);
            one.timeline_start = TimeCode(i64::try_from(i).unwrap());
            one.clone()
        })
        .collect();
    let (marks, result) = review(&doc, 0, 20);
    assert_eq!(marks.len(), 20);
    assert_eq!(result["joins"].as_array().unwrap().len(), 16);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["joins"][15]["cut"], 16);
    assert_eq!(result["examined"], json!(1..17));
    let rest = review(&doc, 17, 20).1;
    assert_eq!(rest["examined"], json!(17..20));
    assert_eq!(rest["joins"][0]["cut"], 17);
    assert_eq!(rest["truncated"], false);
}
