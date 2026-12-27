use kinewright_core::*;
use std::mem::size_of;

fn project() -> Document {
    let cases: serde_json::Value =
        serde_json::from_str(include_str!("support/history_operation_cases.json")).unwrap();
    let mut doc: Document = serde_json::from_value(cases["AddClip"]["document"].clone()).unwrap();
    doc.fps = Rational::new(30_000, 1_001).unwrap();
    doc.tracks[0].kind = TrackKind::Audio;
    doc.media_pool[0].kind = MediaKind::AudioVideo;
    doc.media_pool[0].fps = doc.fps;
    Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at: 3204,
        source: 4000..10_000,
        decoded_frames: 24_000,
    }
    .apply(&mut doc)
    .unwrap();
    doc
}

fn take(doc: &Document) -> MediaAsset {
    MediaAsset {
        id: AssetId(2),
        path: "room.flac".into(),
        name: "Room".into(),
        fps: Rational::new(25, 1).unwrap(),
        duration: TimeCode(4),
        kind: MediaKind::Audio,
        resolution: None,
        ..doc.media_pool[0].clone()
    }
}

#[test]
fn replace_take_wire_form_and_inline_charge() {
    assert_eq!(size_of::<AudioEdit>(), 40);
    let mut doc = project();
    Operation::AddAsset { asset: take(&doc) }
        .apply(&mut doc)
        .unwrap();
    let wire = r#"{"EditSampleAudio":{"clip":1,"edit":{"replace_take":{"asset":2,"decoded_frames":6000}}}}"#;
    let op: Operation = serde_json::from_str(wire).unwrap();
    assert_eq!(serde_json::to_string(&op).unwrap(), wire);
    op.apply(&mut doc).unwrap();
    let clip = &doc.tracks[0].clips[0];
    assert_eq!(clip.asset, AssetId(2));
    assert_eq!(clip.source_range, TimeCode(0)..TimeCode(4));
    assert_eq!(clip.sample_audio().unwrap().source, 0..6000);
    let charge = undo::batch_charge(std::slice::from_ref(&op)).unwrap();
    assert_eq!(charge.encoded, wire.len() as u64);
    assert_eq!(
        charge.decoded,
        undo::batch_charge(&[]).unwrap().decoded + size_of::<Operation>() as u64
    );
    let conversion = edit(
        1,
        AudioEdit::Convert {
            decoded_frames: 6000,
        },
    );
    assert_eq!(
        charge.decoded,
        undo::batch_charge(&[conversion]).unwrap().decoded
    );
    let nested = undo::batch_charge(&[op.inside(CompositeId(1))]).unwrap();
    assert_eq!(
        nested.decoded,
        charge.decoded + size_of::<Operation>() as u64 + 16
    );
}

fn edit(id: u64, edit: AudioEdit) -> Operation {
    Operation::EditSampleAudio {
        clip: ClipId(id),
        edit,
    }
}

fn replace(id: u64, decoded_frames: u64) -> Operation {
    edit(
        id,
        AudioEdit::ReplaceTake {
            asset: AssetId(2),
            decoded_frames,
        },
    )
}

fn round_trip(doc: &Document, operations: Vec<Operation>) -> Document {
    use undo::{History, Record, RetentionPolicy, RoleBounds};
    let mut history =
        History::new(doc.clone(), RetentionPolicy::NeverFold, RoleBounds::TASK).unwrap();
    history.execute(Command::DoBatch(operations)).unwrap();
    let after: Document =
        serde_json::from_slice(&serde_json::to_vec(history.document().as_ref()).unwrap()).unwrap();
    after.validate().unwrap();
    let mut reopened = Record::decode(&history.record().encode().unwrap(), RoleBounds::TASK)
        .unwrap()
        .into_history()
        .unwrap();
    assert_eq!(reopened.document().as_ref(), &after);
    reopened.execute(Command::Undo).unwrap();
    assert_eq!(reopened.document().as_ref(), doc);
    reopened.execute(Command::Redo).unwrap();
    assert_eq!(reopened.document().as_ref(), &after);
    after
}

#[test]
fn replacing_a_middle_cut_preserves_its_envelope_link_picture_and_neighbors() {
    let mut doc = project();
    edit(
        1,
        AudioEdit::Shape {
            fade_in: 1000,
            fade_out: 500,
            gain: vec![
                SampleGain {
                    at: 0,
                    tenth_db: -55,
                },
                SampleGain {
                    at: 5999,
                    tenth_db: 20,
                },
            ],
        },
    )
    .apply(&mut doc)
    .unwrap();
    edit(1, AudioEdit::Split { at: 3804 })
        .apply(&mut doc)
        .unwrap();
    edit(2, AudioEdit::Split { at: 8905 })
        .apply(&mut doc)
        .unwrap();
    doc.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Video,
        name: None,
        sync_lock: true,
        clips: vec![],
    });
    Operation::AddClip {
        track: TrackId(2),
        asset: AssetId(1),
        at: TimeCode(2),
        source: TimeCode(2)..TimeCode(6),
    }
    .apply(&mut doc)
    .unwrap();
    Operation::LinkClips {
        clips: vec![ClipId(2), ClipId(4)],
    }
    .apply(&mut doc)
    .unwrap();
    assert!(doc.tracks[1].clips[0].picture_only);
    let clip = &mut doc.tracks[0].clips[1];
    clip.enabled = false;
    clip.audio_gain_tenth_db = -24;
    clip.effects.push(Effect {
        id: EffectId(1),
        name: "transform".into(),
        parameters: std::collections::BTreeMap::new(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    });
    let asset = MediaAsset {
        duration: TimeCode(3),
        ..take(&doc)
    };
    let after = round_trip(
        &doc,
        vec![
            Operation::AddAsset {
                asset: asset.clone(),
            },
            replace(2, 5101),
        ],
    );
    let audio = after.tracks[0].clips[1].sample_audio().unwrap();
    assert_eq!(audio.project().unwrap(), 3804..8905);
    assert_eq!(audio.envelope().unwrap().offset, 600);
    assert_eq!(audio.envelope().unwrap().length, 6000);
    doc.media_pool.push(asset);
    let expected = &mut doc.tracks[0].clips[1];
    expected.asset = AssetId(2);
    expected.source_range = TimeCode(0)..TimeCode(3);
    let ClipContent::SampleAudio(audio) = &mut expected.content else {
        unreachable!()
    };
    audio.source = 0..5101;
    audio.decoded_frames = 5101;
    assert_eq!(after, doc);
}

#[test]
fn replacing_inside_a_fractional_shot_preserves_both_timelines() {
    let mut doc = project();
    let composite = CompositeId(1);
    Operation::MakeComposite {
        composite,
        name: "Shot".into(),
        clips: vec![ClipId(1)],
    }
    .apply(&mut doc)
    .unwrap();
    let asset = take(&doc);
    let old = doc.composite_timeline(composite).unwrap();
    let before = old.audio_samples(&old.tracks[0].clips[0]).unwrap();
    let after = round_trip(
        &doc,
        vec![
            Operation::AddAsset { asset },
            replace(1, 6000).inside(composite),
        ],
    );
    assert_eq!(after.duration, doc.duration);
    assert_eq!(after.tracks, doc.tracks);
    let inner = after.composite_timeline(composite).unwrap();
    assert_eq!(inner.duration, old.duration);
    let clip = &inner.tracks[0].clips[0];
    assert_eq!(clip.asset, AssetId(2));
    assert_eq!(
        inner.audio_samples(clip).unwrap(),
        AudioSampleSpan {
            source_start: 0,
            source_end: 6000,
            ..before
        }
    );
}

fn refuses(before: &Document, op: &Operation) -> OpError {
    let mut doc = before.clone();
    let error = op.apply(&mut doc).unwrap_err();
    assert_eq!(&doc, before);
    error
}

#[test]
fn take_requires_an_existing_audio_only_asset_and_exact_measurement() {
    let mut doc = project();
    assert_eq!(
        refuses(&doc, &replace(1, 6000)),
        OpError::MissingAsset(AssetId(2))
    );
    doc.media_pool.push(take(&doc));
    for kind in [MediaKind::AudioVideo, MediaKind::Video, MediaKind::Image] {
        let mut other = doc.clone();
        other.media_pool[1].kind = kind;
        assert!(matches!(
            refuses(&other, &replace(1, 6000)),
            OpError::InvalidSampleAudio { .. }
        ));
    }
    for length in [0, 5999, 6001, u64::MAX] {
        assert!(matches!(
            refuses(&doc, &replace(1, length)),
            OpError::InvalidSampleAudio { .. }
        ));
    }
    // The existing asset's other cuts supply an independent length check.
    Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(2),
        at: 9204,
        source: 0..1,
        decoded_frames: 6001,
    }
    .apply(&mut doc)
    .unwrap();
    assert!(matches!(
        refuses(&doc, &replace(1, 6000)),
        OpError::InvalidSampleAudio { .. }
    ));
    assert!(matches!(
        refuses(&doc, &replace(2, 1)),
        OpError::InvalidSampleAudio { .. }
    ));
}

#[test]
fn a_take_cannot_carry_a_repair_even_if_bypassed_or_silent() {
    let mut doc = project();
    doc.media_pool.push(take(&doc));
    for (enabled, attenuation_tenth_db) in [(true, 120), (false, 120), (true, 0)] {
        edit(
            1,
            AudioEdit::SpectralRepair {
                repair: Some(SpectralCorrection {
                    frames: 4050..4100,
                    band_hz: 200..300,
                    attenuation_tenth_db,
                    enabled,
                }),
            },
        )
        .apply(&mut doc)
        .unwrap();
        assert!(matches!(
            refuses(&doc, &replace(1, 6000)),
            OpError::InvalidSampleAudio { .. }
        ));
    }
    edit(1, AudioEdit::SpectralRepair { repair: None })
        .apply(&mut doc)
        .unwrap();
    replace(1, 6000).apply(&mut doc).unwrap();
}

#[test]
fn replacement_cannot_repair_bad_source_timing_or_frame_automation() {
    let mut doc = project();
    doc.media_pool.push(take(&doc));
    for change in [
        |clip: &mut Clip| clip.timeline_start = TimeCode(1),
        |clip: &mut Clip| clip.source_range.start = TimeCode(0),
        |clip: &mut Clip| clip.speed_percent = 200,
        |clip: &mut Clip| clip.audio_fade_in_frames = TimeCode(1),
        |clip: &mut Clip| {
            clip.enabled_curve = Some(Box::new(AutomationCurve {
                keyframes: vec![Keyframe {
                    at: TimeCode(0),
                    value: 1,
                    interpolation: KeyframeInterpolation::Hold,
                    tangent_in: 0,
                    tangent_out: 0,
                }],
                motion: None,
            }));
        },
        |clip: &mut Clip| {
            if let ClipContent::SampleAudio(audio) = &mut clip.content {
                audio.decoded_frames = 9999;
            }
        },
    ] {
        let mut invalid = doc.clone();
        change(&mut invalid.tracks[0].clips[0]);
        assert!(matches!(
            refuses(&invalid, &replace(1, 6000)),
            OpError::InvalidSampleAudio { .. }
        ));
    }
    doc.tracks[0].clips[0].content = ClipContent::Media;
    let clip = &doc.tracks[0].clips[0];
    doc.duration = clip
        .timeline_start
        .checked_add(doc.clip_duration(clip).unwrap())
        .unwrap();
    doc.validate().unwrap();
    assert!(matches!(
        refuses(&doc, &replace(1, 6000)),
        OpError::InvalidSampleAudio { .. }
    ));
}

#[test]
fn an_inherited_shape_must_still_fit_its_own_clock() {
    let mut doc = project();
    doc.media_pool.push(take(&doc));
    edit(
        1,
        AudioEdit::Shape {
            fade_in: 1,
            fade_out: 0,
            gain: vec![],
        },
    )
    .apply(&mut doc)
    .unwrap();
    replace(1, 6000).apply(&mut doc).unwrap();
    for (offset, length) in [(1, 6000), (u64::MAX, 6001), (1, i64::MAX as u64 + 1)] {
        let ClipContent::SampleAudio(audio) = &mut doc.tracks[0].clips[0].content else {
            unreachable!()
        };
        let envelope = audio.settings.as_mut().unwrap().envelope.as_mut().unwrap();
        envelope.offset = offset;
        envelope.length = length;
        assert!(matches!(
            doc.validate(),
            Err(OpError::InvalidSampleAudio { .. })
        ));
    }
}
