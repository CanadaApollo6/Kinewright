use super::*;
use kinewright_core::{AudioEdit, Operation, SampleGain};

fn fixture(source: &Path, lookahead: bool) -> Document {
    let fps = Rational::new(30_000, 1001).unwrap();
    let mut doc = impulse_document(source, fps);
    doc.media_pool[0].fps = Rational::new(25, 1).unwrap();
    doc.media_pool[0].duration = TimeCode(5);
    doc.tracks[0].clips.clear();
    doc.duration = TimeCode::ZERO;
    if !lookahead {
        doc.audio_mix = AudioMix::default();
    }
    doc
}

fn put(doc: &mut Document, at: u64, source: std::ops::Range<u64>) {
    Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at,
        source,
        decoded_frames: 8009,
    }
    .apply(doc)
    .unwrap();
}

fn edit(doc: &mut Document, clip: u64, edit: AudioEdit) {
    Operation::EditSampleAudio {
        clip: ClipId(clip),
        edit,
    }
    .apply(doc)
    .unwrap();
}

fn compare(doc: &Document, expected: &[f32]) {
    let exported = crate::export::mix_audio(doc, &parity_settings(doc.fps)).unwrap();
    assert_eq!(exported.len(), expected.len());
    let error = |a: &[f32], b: &[f32]| {
        assert_eq!(a.len(), b.len());
        a.iter()
            .zip(b)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max)
    };
    let difference = error(&exported, expected);
    assert!(difference <= 1.0e-6, "max error {difference}");
    for (frame, sample) in [
        (0, 0),
        (1, 1601),
        (2, 3203),
        (3, 4804),
        (4, 6406),
        (5, 8008),
    ] {
        if sample * 2 >= exported.len() {
            break;
        }
        let played = AudioMixer::open(doc, TimeCode(frame), 48000, 2, None)
            .unwrap()
            .render_remaining()
            .unwrap();
        let difference = error(&played, &exported[sample * 2..]);
        assert!(
            difference <= 1.0e-6,
            "seek {sample} differs by {difference}"
        );
    }
}

#[test]
fn stereo_impulses_cross_a_picture_boundary_and_reach_the_last_decoded_sample() {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.0; 8009 * 2];
    let mut expected = vec![0.0; 8009 * 2];
    for (source, project, value) in [
        (18, 3202, 0.125),
        (19, 3203, 0.25),
        (71, 3204, 0.375),
        (72, 3205, 0.5),
        (8008, 8008, 0.625),
    ] {
        pcm[2 * source..2 * source + 2].copy_from_slice(&[value, -value]);
        expected[2 * project..2 * project + 2].copy_from_slice(&[value, -value]);
    }
    let media = GeneratedMedia::from_bytes("sample-edits", "wav", &wav_f32(&pcm, 48_000, 2));
    for lookahead in [false, true] {
        let mut doc = fixture(media.path(), lookahead);
        put(&mut doc, 3204, 71..73);
        put(&mut doc, 3202, 18..20);
        put(&mut doc, 8008, 8008..8009);
        compare(&doc, &expected);
        let spans = crate::review_audio_spans(&doc, TimeCode(2)..TimeCode(6)).unwrap();
        assert_eq!(spans.len(), 3);
        assert_eq!(spans[0].source_samples, 19..20);
        assert_eq!(spans[0].project_samples, 3203..3204);
        assert_eq!(spans[1].project_samples, 3204..3206);
        assert_eq!(spans[2].source_samples, 8008..8009);
    }
}

#[test]
fn sample_fades_and_gain_keep_phase_across_split_trim_and_join() {
    crate::initialize_ffmpeg().unwrap();
    let media = GeneratedMedia::from_bytes(
        "sample-envelope",
        "wav",
        &wav_f32(&vec![0.5; 8009 * 2], 48_000, 2),
    );
    let mut doc = fixture(media.path(), false);
    put(&mut doc, 3201, 997..1006);
    edit(
        &mut doc,
        1,
        AudioEdit::Shape {
            fade_in: 3,
            fade_out: 3,
            gain: vec![
                SampleGain { at: 3, tenth_db: 0 },
                SampleGain {
                    at: 4,
                    tenth_db: -200,
                },
            ],
        },
    );
    let mut expected = vec![0.0; 3201 * 2];
    for value in [0.0, 0.25, 0.5, 0.5, 0.05, 0.05, 0.05, 0.025, 0.0] {
        expected.extend([value, value]);
    }
    compare(&doc, &expected);
    edit(&mut doc, 1, AudioEdit::Split { at: 3202 });
    compare(&doc, &expected);
    edit(&mut doc, 1, AudioEdit::Join { right: ClipId(2) });
    compare(&doc, &expected);
    edit(&mut doc, 1, AudioEdit::Trim { source: 999..1005 });
    expected[..3203 * 2].fill(0.0);
    expected.truncate(3209 * 2);
    compare(&doc, &expected);
}

#[test]
fn decoded_length_excludes_frame_padding_and_short_read_is_an_error() {
    crate::initialize_ffmpeg().unwrap();
    let media = GeneratedMedia::from_bytes(
        "sample-tail",
        "wav",
        &wav_f32(&vec![0.5; 8009 * 2], 48_000, 2),
    );
    let cancel = ExportCancellation::default();
    let frames = decoded_audio_frames(media.path(), &cancel).unwrap();
    assert_eq!(frames, 8009);
    let mut doc = fixture(media.path(), false);
    let mut add = Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at: 0,
        source: 8008..8010,
        decoded_frames: frames,
    };
    assert!(add.apply(&mut doc).is_err());
    let Operation::AddSampleAudio { decoded_frames, .. } = &mut add else {
        unreachable!()
    };
    *decoded_frames += 1;
    add.apply(&mut doc).unwrap();
    assert!(crate::export::mix_audio(&doc, &parity_settings(doc.fps)).is_err());
    assert!(
        AudioMixer::open(&doc, TimeCode::ZERO, 48000, 2, None)
            .unwrap()
            .render_remaining()
            .is_err()
    );
}

#[test]
fn resampled_recording_uses_the_same_decoded_clock_as_the_legacy_clip() {
    crate::initialize_ffmpeg().unwrap();
    let pcm = (0_i16..8_820)
        .flat_map(|n| {
            let x = f32::from(n % 119) / 256.0;
            [x, -x]
        })
        .collect::<Vec<_>>();
    let media = GeneratedMedia::from_bytes("sample-rate", "wav", &wav_f32(&pcm, 44_100, 2));
    let frames = decoded_audio_frames(media.path(), &ExportCancellation::default()).unwrap();
    let fps = Rational::new(25, 1).unwrap();
    let mut doc = one_clip_document(media.path(), fps, 5);
    let settings = parity_settings(fps);
    let legacy = crate::export::mix_audio(&doc, &settings).unwrap();
    let n = usize::try_from(frames).unwrap() * 2;
    assert!(n <= legacy.len() && n > 18_000);
    edit(
        &mut doc,
        1,
        AudioEdit::Convert {
            decoded_frames: frames,
        },
    );
    assert_eq!(
        crate::export::mix_audio(&doc, &settings).unwrap(),
        legacy[..n]
    );
    edit(&mut doc, 1, AudioEdit::Split { at: 3333 });
    let split = crate::export::mix_audio(&doc, &settings).unwrap();
    assert_eq!(split.len(), n);
    let difference = split
        .iter()
        .zip(&legacy)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(
        difference <= 1.0e-6,
        "resampled split differs by {difference}"
    );
}

#[test]
fn certified_recording_count_and_late_seek_do_not_need_a_locator() {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.0; 240_003 * 2];
    for at in [150_001, 180_000, 240_002] {
        pcm[at * 2..at * 2 + 2].copy_from_slice(&[0.5, -0.25]);
    }
    let media = GeneratedMedia::from_bytes("sample-certified", "wav", &wav_f32(&pcm, 48_000, 2));
    let lease = interruption_tests::Lease::default();
    let source = lease.source(media.path());
    let _deny = crate::locator::DenyLocatorOpens::enter();
    let cancel = ExportCancellation::default();
    let frames = count_audio_frames(media.path(), Some(&source), &cancel).unwrap();
    assert_eq!(frames, 240_003);
    let late = decode_audio_samples_with_source(
        media.path(),
        150_001..frames,
        true,
        48000,
        2,
        &cancel,
        Some(&source),
    )
    .unwrap();
    assert_eq!(late, pcm[150_001 * 2..]);
    lease.go_away(0, 1);
    assert!(count_audio_frames(media.path(), Some(&source), &cancel).is_err());
    assert!(lease.was_missed());
}
