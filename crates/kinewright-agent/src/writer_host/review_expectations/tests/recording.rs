use super::*;
use kinewright_core::{AudioEdit, Operation};
use kinewright_media::{StoredSourceTranscript, test_support::GeneratedMedia};

pub(super) fn recording(delay: &str, fps: u32) -> (GeneratedMedia, MediaAsset) {
    kinewright_media::initialize_ffmpeg().unwrap();
    let file = GeneratedMedia::ffmpeg(
        "review-clock",
        &[
            "-f",
            "lavfi",
            "-i",
            &format!("color=black:s=32x32:r={fps}:d=1"),
            "-itsoffset",
            delay,
            "-f",
            "lavfi",
            "-i",
            "aevalsrc=0.25|-0.25:s=48000:n=960:d=0.8",
            "-c:v",
            "libx264",
            "-c:a",
            "pcm_s16le",
        ],
        "mkv",
    );
    let mut media = asset(1, MediaKind::AudioVideo);
    media.path = file.path().into();
    media.source_fingerprint = kinewright_media::source_fingerprint(file.path()).unwrap();
    media.resolution = Some((32, 32));
    media.fps = Rational::new(fps, 1).unwrap();
    media.duration = TimeCode(i64::from(fps));
    (file, media)
}

pub(super) fn admitted(doc: &Document, delay: i64) -> OwnedInputManifest {
    let mut pinned = manifest(doc);
    let entry = &mut pinned.entries[0];
    let mut profile = entry.media_interpretation().unwrap();
    profile.video.as_mut().unwrap().time_base = (1, 1000);
    let audio = profile.audio.as_mut().unwrap();
    audio.time_base = (1, 1000);
    audio.timestamp_origin = delay;
    let encoded = profile.canonical().unwrap();
    let hash = kinewright_media::sha256_bytes(encoded.as_bytes());
    entry.object.byte_length = doc.media_pool[0].source_fingerprint.byte_len.unwrap();
    entry.entry_id = format!(
        "media:1:{}:{}:{hash}",
        entry.object.sha256, entry.object.byte_length
    );
    entry.profile = Some(encoded);
    pinned
}

pub(super) fn measured(doc: &Document, delay: i64, words: &[Word]) -> ReviewExpectations {
    let manifest = admitted(doc, delay);
    let sources = load_source_transcripts(doc, &manifest, |_, _, _| {
        StoredSourceTranscript::fixture(
            &doc.media_pool[0],
            words
                .iter()
                .map(|w| word(&w.text, w.start_micros, w.end_micros))
                .collect(),
        )
        .map(Some)
    })
    .unwrap();
    derive(doc, &manifest, &sources.review(), &annotations()).unwrap()
}

fn mixed() -> (GeneratedMedia, Document) {
    let (file, media) = recording("0.2", 25);
    let mut audio = track(1, vec![clip(1, 1, 0, 0, 25), clip(2, 1, 25, 0, 25)]);
    audio.kind = TrackKind::Audio;
    let mut document = Document {
        fps: media.fps,
        duration: TimeCode(50),
        tracks: vec![audio],
        media_pool: vec![media],
        ..Document::default()
    };
    for edit in [
        AudioEdit::Convert {
            decoded_frames: 48_000,
        },
        AudioEdit::Trim {
            source: 9_600..17_280,
        },
    ] {
        Operation::EditSampleAudio {
            clip: ClipId(1),
            edit,
        }
        .apply(&mut document)
        .unwrap();
    }
    (file, document)
}

#[test]
fn recording_clock_reviews_a_delayed_word_and_an_ordinary_copy() {
    let (_file, doc) = mixed();
    let words = [word("yes", 0, 160_000)];
    let result = measured(&doc, 200, &words);
    assert!(result.kept_words.is_determined());
    assert_eq!(
        result
            .kept_words
            .known()
            .map(|item| (item.word_index, item.output.clone(), item.clipped))
            .collect::<Vec<_>>(),
        [
            (0, us(200_000)..us(360_000), false),
            (0, us(1_000_000)..us(1_160_000), false)
        ]
    );
    assert_eq!(result.segments[0].source, us(200_000)..us(360_000));
    let wrong = measured(&doc, 0, &words);
    assert_eq!(wrong.uncovered_speech_segments, [result.segments[0].id]);
    assert_eq!(wrong.kept_words.known().count(), 1);
    assert_ne!(
        result.transcripts[0].revision_sha256,
        wrong.transcripts[0].revision_sha256
    );
}

#[test]
fn recording_clock_leaves_only_sample_edits_uncovered_without_a_measurement() {
    let (_file, doc) = mixed();
    let manifest = admitted(&doc, 200);
    let sources = load_source_transcripts(&doc, &manifest, |_, _, _| {
        Ok(Some(stored_transcript(1, 800_000)))
    })
    .unwrap();
    let result = derive(&doc, &manifest, &sources.review(), &annotations()).unwrap();
    assert!(!result.kept_words.is_determined());
    assert_eq!(result.uncovered_speech_segments, [result.segments[0].id]);
    assert_eq!(result.kept_words.known().count(), 2);
}

#[test]
fn recording_clock_one_word_can_have_two_speech_windows() {
    let (file, mut doc) = mixed();
    let shifted = GeneratedMedia::ffmpeg(
        "review-gap",
        &[
            "-i",
            file.path().to_str().unwrap(),
            "-c",
            "copy",
            "-bsf:a",
            r"setts=ts=TS+gte(TS\,280)*30",
        ],
        "mkv",
    );
    doc.media_pool[0].path = shifted.path().into();
    doc.media_pool[0].source_fingerprint =
        kinewright_media::source_fingerprint(shifted.path()).unwrap();
    let result = measured(&doc, 200, &[word("split", 40_000, 120_000)]);
    assert!(result.kept_words.is_determined());
    let occurrences = result.kept_words.known().collect::<Vec<_>>();
    assert_eq!(occurrences.len(), 2);
    assert_eq!(occurrences[0].output, us(240_000)..us(350_000));
    assert!(!occurrences[0].clipped);
    assert_eq!(
        result.speech_windows.known().cloned().collect::<Vec<_>>(),
        [
            us(240_000)..us(280_000),
            us(310_000)..us(350_000),
            us(1_040_000)..us(1_120_000)
        ]
    );
}

#[test]
fn recording_clock_preserves_the_frame_only_revision_and_does_not_invent_tail_coverage() {
    let (_file, mut doc) = mixed();
    let words = [word("yes", 0, 160_000)];
    Operation::EditSampleAudio {
        clip: ClipId(1),
        edit: AudioEdit::Trim {
            source: 9_600..48_000,
        },
    }
    .apply(&mut doc)
    .unwrap();
    // The 16 kHz recognizer never receives the decoder's final filter tail.
    let full = measured(&doc, 200, &words);
    assert_eq!(full.uncovered_speech_segments, [full.segments[0].id]);
    assert_eq!(full.kept_words.known().count(), 2);
    doc.tracks[0].clips.retain(|c| c.id == ClipId(2));
    let ordinary = measured(&doc, 200, &words);
    assert!(ordinary.kept_words.is_determined());
    assert_eq!(
        ordinary.transcripts[0].revision_sha256,
        digest(&("fixture", &words)).unwrap()
    );
}
