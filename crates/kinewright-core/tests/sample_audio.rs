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

fn round_trip(doc: &mut Document, operation: Operation) {
    use undo::{History, Record, RetentionPolicy, RoleBounds};
    let before = doc.clone();
    operation.apply(doc).unwrap();
    let mut history =
        History::new(before.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    history.execute(Command::Do(operation)).unwrap();
    let mut reopened = Record::decode(&history.record().encode().unwrap(), RoleBounds::TASK)
        .unwrap()
        .into_history()
        .unwrap();
    assert_eq!(reopened.document().as_ref(), doc);
    reopened.execute(Command::Undo).unwrap();
    assert_eq!(reopened.document().as_ref(), &before);
    reopened.execute(Command::Redo).unwrap();
    assert_eq!(reopened.document().as_ref(), doc);
}

#[test]
fn adding_a_later_shot_keeps_adjacent_samples_in_playback_order() {
    let mut doc = project();
    for at in [3204, 3203] {
        add(at, 0..1).apply(&mut doc).unwrap();
    }
    Operation::AddComposite {
        composite: CompositeId(1),
        name: "Later".into(),
    }
    .apply(&mut doc)
    .unwrap();
    let before = doc.tracks[0].clips.clone();
    round_trip(
        &mut doc,
        Operation::AddCompositeClip {
            track: TrackId(1),
            composite: CompositeId(1),
            at: TimeCode(4),
            source: TimeCode(0)..TimeCode(2),
        },
    );
    assert_eq!(&doc.tracks[0].clips[..2], &before);
}

fn make_and_break(fps: Rational, at: u64, local: u64) {
    let mut doc = project();
    doc.fps = fps;
    add(at, 96..156).apply(&mut doc).unwrap();
    shape().apply(&mut doc).unwrap();
    let original = doc.tracks[0].clips[0].clone();
    let span = doc.timeline().audio_samples(&original).unwrap();
    round_trip(
        &mut doc,
        Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Sound".into(),
            clips: vec![original.id],
        },
    );
    let shot = doc.composite_timeline(CompositeId(1)).unwrap();
    let inner = &shot.tracks[0].clips[0];
    let inside = shot.audio_samples(inner).unwrap();
    assert_eq!(inside.project_start, local);
    assert_eq!(inside.project_end, local + 60);
    assert_eq!((inside.source_start, inside.source_end), (96, 156));
    let shown = &doc.tracks[0].clips[0];
    let origin = frame_to_samples(shown.timeline_start, AUDIO_EDIT_RATE, fps);
    assert_eq!(origin + inside.project_start, span.project_start);
    assert_eq!(origin + inside.project_end, span.project_end);
    let apart = Operation::BreakComposite {
        clips: vec![shown.id],
    };
    round_trip(&mut doc, apart);
    let restored = &doc.tracks[0].clips[0];
    assert_eq!(doc.timeline().audio_samples(restored).unwrap(), span);
    assert_eq!(restored.sample_audio(), original.sample_audio());
}

#[test]
fn shot_at_25_fps_preserves_sample_timing_and_shape() {
    make_and_break(Rational::new(25, 1).unwrap(), 1920, 0);
}

#[test]
fn fractional_shot_preserves_sample_timing_and_shape() {
    make_and_break(Rational::new(30_000, 1_001).unwrap(), 3204, 1);
}

#[test]
fn fractional_insert_plan_matches_the_ripple_on_locked_picture() {
    let mut doc = project();
    add(1601, 0..1602).apply(&mut doc).unwrap();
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
    Operation::AddClip {
        track: TrackId(2),
        asset: AssetId(1),
        at: TimeCode(5),
        source: TimeCode(0)..TimeCode(2),
    }
    .apply(&mut doc)
    .unwrap();
    let copied = CopiedClips::copy(&doc, &[ClipId(1)].into()).unwrap();
    assert_eq!(copied.duration(), TimeCode(1));
    let plan = copied
        .paste(&doc, TimeCode(5), ThreePointMode::Insert)
        .unwrap();
    for operation in plan.operations {
        round_trip(&mut doc, operation);
    }
    let pasted = doc.tracks[0].clips[1].sample_audio().unwrap();
    assert_eq!(pasted.project().unwrap(), 8008..9610);
    let picture = doc.tracks[1].clips[0].timeline_start;
    assert_eq!(picture, TimeCode(7));
    assert_eq!(plan.duration, picture.checked_sub(TimeCode(5)).unwrap());
}

#[test]
fn a_fractional_shot_keeps_the_last_sample_of_a_long_frame() {
    let mut doc = project();
    // Frame 6 has 1602 samples. A shot playing only frame 0 has room for 1601.
    add(9609, 0..1602).apply(&mut doc).unwrap();
    let original = doc.tracks[0].clips[0].clone();
    round_trip(
        &mut doc,
        Operation::MakeComposite {
            composite: CompositeId(1),
            name: "Long frame".into(),
            clips: vec![original.id],
        },
    );
    let shown = &doc.tracks[0].clips[0];
    assert_eq!(shown.timeline_start, TimeCode(6));
    assert_eq!(doc.duration, TimeCode(7));
    let shot = doc.composite_timeline(CompositeId(1)).unwrap();
    let inner = shot.audio_samples(&shot.tracks[0].clips[0]).unwrap();
    let sample = |frame| frame_to_samples(frame, AUDIO_EDIT_RATE, doc.fps);
    assert_eq!(inner.project_start, sample(shown.source_range.start));
    assert_eq!(inner.project_end, sample(shown.source_range.end));
    assert_eq!(inner.project_end - inner.project_start, 1602);
    let apart = Operation::BreakComposite {
        clips: vec![shown.id],
    };
    round_trip(&mut doc, apart);
    assert_eq!(
        doc.tracks[0].clips[0].sample_audio(),
        original.sample_audio()
    );
}

#[test]
fn a_fractional_overwrite_plan_can_shrink_at_its_destination() {
    let mut doc = project();
    add(8008, 0..1602).apply(&mut doc).unwrap();
    let copied = CopiedClips::copy(&doc, &[ClipId(1)].into()).unwrap();
    assert_eq!(copied.duration(), TimeCode(2));
    let plan = copied
        .paste(&doc, TimeCode(1), ThreePointMode::Overwrite)
        .unwrap();
    for operation in plan.operations {
        round_trip(&mut doc, operation);
    }
    let pasted = doc.tracks[0].clips[0].sample_audio().unwrap();
    assert_eq!(pasted.project().unwrap(), 1601..3203);
    assert_eq!(plan.duration, TimeCode(1));
}

fn trimmed_shot(at: u64, source: std::ops::Range<u64>, end: i64) -> Document {
    let mut doc = project();
    add(0, 0..1).apply(&mut doc).unwrap();
    add(at, source).apply(&mut doc).unwrap();
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Window".into(),
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut doc)
    .unwrap();
    Operation::AddCompositeClip {
        track: TrackId(1),
        composite: CompositeId(1),
        at: TimeCode(5),
        source: TimeCode(1)..TimeCode(end),
    }
    .apply(&mut doc)
    .unwrap();
    doc
}

#[test]
fn breaking_a_trimmed_shot_uses_both_absolute_sample_boundaries() {
    let mut doc = trimmed_shot(3204, 20..40, 3);
    let shown = doc.tracks[0].clips[1].id;
    round_trip(&mut doc, Operation::BreakComposite { clips: vec![shown] });
    let restored = doc.tracks[0].clips[1].sample_audio().unwrap();
    // Source window starts at 1601. Frame 5 starts at 8008.
    assert_eq!(restored.project().unwrap(), 9611..9631);
    assert_eq!(restored.source, 20..40);
}

#[test]
fn breaking_a_shorter_shot_cannot_expose_an_extra_sample() {
    let mut doc = trimmed_shot(1601, 0..1602, 2);
    let before = doc.clone();
    let apart = Operation::BreakComposite {
        clips: vec![doc.tracks[0].clips[1].id],
    };
    assert!(matches!(
        apart.apply(&mut doc),
        Err(OpError::CompositeNotBreakable { .. })
    ));
    assert_eq!(doc, before);
}

#[test]
fn device_selection_uses_its_source_origin_even_when_cropped() {
    let mut doc = project();
    add(159, 160..3360).apply(&mut doc).unwrap();
    let clip = &doc.tracks[0].clips[0];
    let span = |start, end| {
        AudioSampleSpan::for_run(
            clip,
            &(TimeCode(start)..TimeCode(end)),
            doc.fps,
            &clip.source_range,
            doc.media_pool[0].fps,
            44_100,
        )
    };
    let whole = span(0, 3);
    assert_eq!((whole.project_start, whole.project_end), (146, 3086));
    assert_eq!((whole.source_start, whole.source_end), (147, 3087));
    let middle = span(1, 2);
    assert_eq!((middle.project_start, middle.project_end), (1471, 2942));
    assert_eq!((middle.source_start, middle.source_end), (1472, 2943));
}

#[test]
fn nested_long_frame_keeps_linked_picture_and_sound_in_the_same_window() {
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
            at: TimeCode(6),
            source: TimeCode(1)..TimeCode(2),
        }
        .apply(&mut doc)
        .unwrap();
    }
    Operation::LinkClips {
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut doc)
    .unwrap();
    edit(
        1,
        AudioEdit::Convert {
            decoded_frames: 8008,
        },
    )
    .apply(&mut doc)
    .unwrap();
    let original = doc.tracks[0].clips[0].sample_audio().unwrap().clone();
    assert_eq!(original.project().unwrap(), 9609..11211);
    let pair = |doc: &Document| doc.tracks.iter().map(|track| track.clips[0].id).collect();
    for id in 1..=2 {
        let clips = pair(&doc);
        round_trip(
            &mut doc,
            Operation::MakeComposite {
                composite: CompositeId(id),
                name: format!("Long frame {id}"),
                clips,
            },
        );
        let sound = &doc.tracks[0].clips[0];
        let picture = &doc.tracks[1].clips[0];
        assert!(sound.link.is_some());
        assert_eq!(picture.link, sound.link);
        assert_eq!(picture.timeline_start, TimeCode(6));
        assert_eq!(doc.timeline().clip_duration(picture).unwrap(), TimeCode(1));
        assert_eq!(doc.duration, TimeCode(7));
        assert_eq!(picture.source_range, sound.source_range);
        let window = sound.source_range.clone();
        let sample = |frame| frame_to_samples(frame, AUDIO_EDIT_RATE, doc.fps);
        assert_eq!(sample(window.end) - sample(window.start), 1602);
    }
    for _ in 0..2 {
        let clips = pair(&doc);
        round_trip(&mut doc, Operation::BreakComposite { clips });
    }
    assert_eq!(doc.tracks[0].clips[0].sample_audio(), Some(&original));
    let picture = &doc.tracks[1].clips[0];
    assert!(picture.picture_only);
    assert_eq!(picture.timeline_start, TimeCode(6));
    assert_eq!(picture.source_range, TimeCode(1)..TimeCode(2));
}
