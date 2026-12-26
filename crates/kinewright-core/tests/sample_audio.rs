use kinewright_core::*;
#[path = "support/history_oracle.rs"]
mod history_oracle;
use history_oracle::ApplyHistoryOracle;

fn project() -> Document {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("support/history_operation_cases.json")).unwrap();
    let mut doc: Document = serde_json::from_value(cases["AddClip"]["document"].clone()).unwrap();
    doc.fps = Rational::new(30_000, 1_001).unwrap();
    doc.media_pool[0].fps = Rational::new(25, 1).unwrap();
    doc.media_pool[0].kind = MediaKind::AudioVideo;
    doc.tracks[0].kind = TrackKind::Audio;
    doc
}

#[test]
fn journal_places_two_adjacent_samples_in_one_picture() {
    let mut doc = project();
    for at in [3204, 3203] {
        let operation: Operation = serde_json::from_value(serde_json::json!({
            "AddSampleAudio":{"track":1,"asset":1,"at":at,"source":{"start":8007,"end":8008},"decoded_frames":8008}
        })).unwrap();
        operation.apply_with_history_oracle(&mut doc).unwrap();
    }
    let clips = &doc.tracks[0].clips;
    assert_eq!(clips[0].id, ClipId(2));
    assert_eq!(clips[1].id, ClipId(1));
    assert_eq!(clips[0].timeline_start, TimeCode(2));
    assert_eq!(doc.duration, TimeCode(3));
}

fn add(at: u64, source: std::ops::Range<u64>) -> Operation {
    Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at,
        source,
        decoded_frames: 8008,
    }
}

fn edit(id: u64, edit: AudioEdit) -> Operation {
    Operation::EditSampleAudio {
        clip: ClipId(id),
        edit,
    }
}

fn shape() -> Operation {
    edit(
        1,
        AudioEdit::Shape {
            fade_in: 4,
            fade_out: 3,
            gain: vec![
                SampleGain {
                    at: 1,
                    tenth_db: -60,
                },
                SampleGain {
                    at: 24,
                    tenth_db: 0,
                },
            ],
        },
    )
}

#[test]
fn split_trim_slip_move_and_paste_keep_the_original_envelope_clock() {
    let mut doc = project();
    let run = |doc: &mut Document, op: Operation| op.apply_with_history_oracle(doc).unwrap();
    run(&mut doc, add(3202, 96..156));
    run(&mut doc, shape());
    let whole = doc.clone();
    run(&mut doc, edit(1, AudioEdit::Split { at: 3204 }));
    assert_eq!(
        doc.tracks[0].clips[0].sample_audio().unwrap().source,
        96..98
    );
    let divided = doc.clone();
    run(&mut doc, edit(1, AudioEdit::Join { right: ClipId(2) }));
    assert_eq!(doc, whole);
    doc = divided;
    run(&mut doc, edit(2, AudioEdit::Trim { source: 103..144 }));
    run(&mut doc, edit(2, AudioEdit::Slip { source_start: 7967 }));
    run(
        &mut doc,
        edit(
            2,
            AudioEdit::Move {
                track: TrackId(1),
                at: 3206,
            },
        ),
    );
    let right = doc.tracks[0].clips[1].sample_audio().unwrap();
    assert_eq!(right.project().unwrap(), 3206..3247);
    assert_eq!(right.source, 7967..8008);
    assert_eq!(right.envelope().unwrap().offset, 7);
    let copied = CopiedClips::copy(&doc, &[ClipId(1), ClipId(2)].into()).unwrap();
    let plan = copied
        .paste(&doc, TimeCode(5), ThreePointMode::Overwrite)
        .unwrap();
    for operation in plan.operations {
        run(&mut doc, operation);
    }
    let clips = &doc.tracks[0].clips;
    let pasted = clips[3].sample_audio().unwrap();
    assert_eq!(pasted.at, 8008 + 3206 - 1601);
    assert_eq!(pasted.at - clips[2].sample_audio().unwrap().at, 4);
    assert_eq!(pasted.settings, clips[1].sample_audio().unwrap().settings);
}

#[test]
fn exact_edits_refuse_bad_bounds_retiming_and_frame_collisions_atomically() {
    let mut doc = project();
    add(3202, 0..100).apply(&mut doc).unwrap();
    let before = doc.clone();
    for op in [
        add(3201, 0..2),
        add(3302, 0..8009),
        add(3302, 0..0),
        add(u64::MAX, 0..1),
        edit(
            1,
            AudioEdit::Move {
                track: TrackId(1),
                at: i64::MAX as u64,
            },
        ),
        edit(
            1,
            AudioEdit::Trim {
                source: std::ops::Range { start: 2, end: 1 },
            },
        ),
        edit(
            1,
            AudioEdit::Slip {
                source_start: u64::MAX,
            },
        ),
        edit(1, AudioEdit::Split { at: 3202 }),
        edit(1, AudioEdit::Split { at: 3302 }),
        edit(
            1,
            AudioEdit::Shape {
                fade_in: u64::MAX,
                fade_out: 3,
                gain: vec![],
            },
        ),
        edit(
            1,
            AudioEdit::Shape {
                fade_in: 0,
                fade_out: 0,
                gain: vec![SampleGain {
                    at: 100,
                    tenth_db: 1,
                }],
            },
        ),
        Operation::SetClipSpeed {
            clip: ClipId(1),
            speed_percent: 50,
        },
        Operation::MoveClip {
            clip: ClipId(1),
            to_track: TrackId(1),
            to: TimeCode(10),
        },
        Operation::SplitClip {
            clip: ClipId(1),
            at: TimeCode(2),
        },
        Operation::RippleDeleteClip { clip: ClipId(1) },
        Operation::AddClip {
            track: TrackId(1),
            asset: AssetId(1),
            at: TimeCode(2),
            source: TimeCode(0)..TimeCode(4),
        },
    ] {
        op.apply(&mut doc).expect_err("invalid audio edit");
        assert_eq!(doc, before, "{op:?}");
    }
    let mut raw = serde_json::to_value(&doc).unwrap();
    raw["tracks"][0]["clips"][0]["content"]["sample_audio"]["at"] = 0.into();
    assert!(matches!(
        serde_json::from_value::<Document>(raw).unwrap().validate(),
        Err(OpError::InvalidSampleAudio { .. })
    ));
}

#[test]
fn converting_linked_sound_preserves_picture_and_undo_restores_legacy_bytes() {
    use undo::{History, Record, RetentionPolicy, RoleBounds};
    let mut doc = project();
    doc.media_pool[0].fps = doc.fps;
    doc.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![],
    });
    for track in [1, 2] {
        Operation::AddClip {
            track: TrackId(track),
            asset: AssetId(1),
            at: TimeCode(2),
            source: TimeCode(2)..TimeCode(5),
        }
        .apply(&mut doc)
        .unwrap();
    }
    Operation::LinkClips {
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut doc)
    .unwrap();
    let before = serde_json::to_string(&doc).unwrap();
    assert!(!before.contains("sample_audio"));
    let picture = &doc.tracks[1].clips[0];
    assert!(picture.picture_only);
    let mut history =
        History::new(doc.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    let convert = edit(
        1,
        AudioEdit::Convert {
            decoded_frames: 8008,
        },
    );
    history.execute(Command::Do(convert.clone())).unwrap();
    let audio = history
        .document()
        .timeline()
        .audio_samples(&history.document().tracks[0].clips[0])
        .unwrap();
    assert_eq!(
        (
            audio.project_start,
            audio.project_end,
            audio.source_start,
            audio.source_end
        ),
        (3203, 8008, 3203, 8008)
    );
    history
        .execute(Command::DoBatch(vec![
            shape(),
            edit(1, AudioEdit::Split { at: 3205 }),
        ]))
        .unwrap();
    let after = history.document().clone();
    let encoded = history.record().encode().unwrap();
    let mut reopened = Record::decode(&encoded, RoleBounds::TASK)
        .unwrap()
        .into_history()
        .unwrap();
    assert_eq!(reopened.document().as_ref(), after.as_ref());
    assert_eq!(&after.tracks[1].clips[0], picture);
    assert!(!after.clip_plays_media(picture));
    reopened.execute(Command::Undo).unwrap();
    reopened.execute(Command::Undo).unwrap();
    assert_eq!(
        serde_json::to_string(reopened.document().as_ref()).unwrap(),
        before
    );
    reopened.execute(Command::Redo).unwrap();
    reopened.execute(Command::Redo).unwrap();
    assert_eq!(reopened.document().as_ref(), after.as_ref());
    Operation::SetClipSpeed {
        clip: ClipId(1),
        speed_percent: 200,
    }
    .apply(&mut doc)
    .unwrap();
    assert!(matches!(
        convert.apply(&mut doc),
        Err(OpError::InvalidSampleAudio { .. })
    ));
}

#[test]
fn pasting_a_sample_cannot_overwrite_an_entire_frame() {
    let mut doc = project();
    add(0, 0..1).apply(&mut doc).unwrap();
    add(3204, 1..2).apply(&mut doc).unwrap();
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(5),
        source: TimeCode(0)..TimeCode(2),
    }
    .apply(&mut doc)
    .unwrap();
    let copy = CopiedClips::copy(&doc, &[ClipId(1)].into()).unwrap();
    let adjacent = copy
        .paste(&doc, TimeCode(2), ThreePointMode::Overwrite)
        .unwrap();
    apply_batch(&mut doc, &adjacent.operations).unwrap();
    let clips = &doc.tracks[0].clips;
    assert_eq!(clips[1].sample_audio().unwrap().at, 3203);
    assert_eq!(clips[2].sample_audio().unwrap().at, 3204);
    let before = doc.clone();
    let colliding = copy
        .paste(&doc, TimeCode(5), ThreePointMode::Overwrite)
        .unwrap();
    assert!(apply_batch(&mut doc, &colliding.operations).is_err());
    assert_eq!(doc, before);
}

#[test]
fn frame_ripple_respects_sound_track_sync_lock_without_rounding() {
    let mut doc = project();
    add(3204, 0..1).apply(&mut doc).unwrap();
    doc.tracks[0].sync_lock = true;
    Operation::AddTrack {
        track: Track {
            id: TrackId(2),
            kind: TrackKind::Video,
            name: None,
            sync_lock: true,
            clips: vec![],
        },
    }
    .apply(&mut doc)
    .unwrap();
    let ripple = Operation::RippleInsertGap {
        track: TrackId(2),
        at: TimeCode(1),
        duration: TimeCode(1),
    };
    let before = doc.clone();
    assert!(matches!(
        ripple.apply(&mut doc),
        Err(OpError::InvalidSampleAudio { .. })
    ));
    assert_eq!(doc, before);
    Operation::SetTrackSyncLock {
        track: TrackId(1),
        locked: false,
    }
    .apply(&mut doc)
    .unwrap();
    ripple.apply(&mut doc).unwrap();
    assert_eq!(doc.tracks[0].clips, before.tracks[0].clips);
}

#[test]
fn clearing_the_last_processing_setting_releases_the_box_and_wire_data() {
    let mut doc = project();
    add(0, 0..100).apply(&mut doc).unwrap();
    let plain = serde_json::to_string(&doc).unwrap();
    assert!(
        doc.tracks[0].clips[0]
            .sample_audio()
            .unwrap()
            .settings
            .is_none()
    );
    shape().apply_with_history_oracle(&mut doc).unwrap();
    assert!(
        doc.tracks[0].clips[0]
            .sample_audio()
            .unwrap()
            .envelope()
            .is_some()
    );
    edit(
        1,
        AudioEdit::Shape {
            fade_in: 0,
            fade_out: 0,
            gain: Vec::new(),
        },
    )
    .apply_with_history_oracle(&mut doc)
    .unwrap();
    assert_eq!(serde_json::to_string(&doc).unwrap(), plain);
}

#[test]
fn source_projection_must_fit_the_assets_frame_clock() {
    let mut doc = project();
    doc.media_pool[0].fps = Rational::new(96_000, 1).unwrap();
    let before = doc.clone();
    let end = i64::MAX as u64;
    let op = Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at: 0,
        source: end - 1..end,
        decoded_frames: end,
    };
    assert!(matches!(
        op.apply(&mut doc),
        Err(OpError::InvalidSampleAudio { .. })
    ));
    assert_eq!(doc, before);
}
