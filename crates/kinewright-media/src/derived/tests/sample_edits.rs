use super::*;
use crate::transcript::map_timeline_words;
use kinewright_core::{AssetTranscript, AudioEdit, Operation, TranscriptWord};

fn edit(document: &mut Document, edit: AudioEdit) {
    Operation::EditSampleAudio {
        clip: ClipId(1),
        edit,
    }
    .apply(document)
    .unwrap();
}

fn recording() -> Document {
    let mut document = fixture_document();
    document.tracks[0].kind = TrackKind::Audio;
    document.fps = Rational::new(30_000, 1_001).unwrap();
    let clip = &document.tracks[0].clips[0];
    document.duration = clip
        .timeline_start
        .checked_add(document.clip_duration(clip).unwrap())
        .unwrap();
    document.validate().unwrap();
    edit(
        &mut document,
        AudioEdit::Convert {
            decoded_frames: 200_000,
        },
    );
    edit(
        &mut document,
        AudioEdit::Trim {
            source: 20_001..24_000,
        },
    );
    edit(
        &mut document,
        AudioEdit::Move {
            track: TrackId(1),
            at: 2_804,
        },
    );
    document
}

// At 24 fps, source frame 11 starts at sample 22,000. Move it from 4,803
// to 4,804, the first sample of project frame 3 at 30000/1001 fps.
fn nudge(document: &mut Document) {
    edit(
        document,
        AudioEdit::Move {
            track: TrackId(1),
            at: 2_805,
        },
    );
}

#[test]
fn words_follow_the_sample_cut_and_keep_their_source_frames() {
    let mut document = recording();
    let transcript = Arc::new(AssetTranscript {
        asset: AssetId(1),
        content_sha256: "fixture".into(),
        source_fps: document.media_pool[0].fps,
        words: vec![TranscriptWord {
            source_start: TimeCode(11),
            source_end: TimeCode(13),
            text: "hello".into(),
            speaker: Some("A".into()),
        }],
    });
    let words = |doc: &Document, range| {
        map_timeline_words(doc, range, |_| Some(Arc::clone(&transcript))).unwrap()
    };
    let frame_two = Some(TimeCode(2)..TimeCode(3));
    assert_eq!(words(&document, frame_two.clone()).len(), 1);
    nudge(&mut document);
    assert!(words(&document, frame_two).is_empty());
    edit(&mut document, AudioEdit::Split { at: 4_805 });
    let mapped = words(&document, None);
    assert_eq!(mapped.len(), 2);
    for (word, clip) in mapped.iter().zip(&document.tracks[0].clips) {
        assert_eq!(word.clip, clip.id);
        assert_eq!(word.speaker.as_deref(), Some("A"));
        assert_eq!(
            word.source_start..word.source_end,
            TimeCode(11)..TimeCode(12)
        );
    }
    assert_eq!(
        mapped[0].project_start..mapped[0].project_end,
        TimeCode(3)..TimeCode(4)
    );
    assert_eq!(
        mapped[1].project_start..mapped[1].project_end,
        TimeCode(3)..TimeCode(5)
    );
}

#[test]
fn silence_uses_only_samples_remaining_on_each_side_of_the_split() {
    let mut document = recording();
    nudge(&mut document);
    edit(&mut document, AudioEdit::Split { at: 4_804 });
    let silences = Arc::new(AssetSilences {
        asset: AssetId(1),
        content_sha256: "fixture".into(),
        source_fps: document.media_pool[0].fps,
        source_frames: TimeCode(100),
        threshold_dbfs_hundredths: DEFAULT_SILENCE_THRESHOLD_DBFS_HUNDREDTHS,
        window_milliseconds: DEFAULT_SILENCE_WINDOW_MILLISECONDS,
        spans: vec![SilenceSpan {
            source_start: TimeCode(9),
            source_end: TimeCode(13),
        }],
    });
    let mapped = |range, minimum| {
        map_timeline_silences(&document, range, TimeCode(minimum), |_| {
            Some(Arc::clone(&silences))
        })
        .unwrap()
    };
    let all = mapped(None, 1);
    assert_eq!(all.len(), 2);
    assert_eq!(
        all[0].source_start..all[0].source_end,
        TimeCode(10)..TimeCode(11)
    );
    assert_eq!(
        all[0].project_start..all[0].project_end,
        TimeCode(1)..TimeCode(3)
    );
    assert_eq!(
        all[1].source_start..all[1].source_end,
        TimeCode(11)..TimeCode(12)
    );
    assert_eq!(
        all[1].project_start..all[1].project_end,
        TimeCode(3)..TimeCode(5)
    );
    assert!(mapped(None, 2).is_empty());
    assert_eq!(mapped(Some(TimeCode(3)..TimeCode(4)), 1), all[1..]);
}

#[test]
fn beat_belongs_only_to_the_piece_containing_its_onset() {
    let mut document = recording();
    let beats = Arc::new(AssetBeats {
        asset: AssetId(1),
        content_sha256: "fixture".into(),
        source_fps: document.media_pool[0].fps,
        source_frames: TimeCode(100),
        estimated_bpm_milli: 120_000,
        beats: (10..=12)
            .map(|frame| BeatMarker {
                source_frame: TimeCode(frame),
                strength_basis_points: 9_000,
            })
            .collect(),
    });
    let mapped = |doc: &Document, range| {
        map_timeline_beats(doc, range, 9_000, |_| Some(Arc::clone(&beats))).unwrap()
    };
    let before = mapped(&document, None);
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].source_frame, TimeCode(11));
    assert_eq!(before[0].project_frame, TimeCode(2));
    nudge(&mut document);
    edit(&mut document, AudioEdit::Split { at: 4_804 });
    let after = mapped(&document, None);
    assert_eq!(after.len(), 1);
    assert_eq!(after[0].clip, document.tracks[0].clips[1].id);
    assert_eq!(after[0].project_frame, TimeCode(3));
    assert!(mapped(&document, Some(TimeCode(2)..TimeCode(3))).is_empty());
}
