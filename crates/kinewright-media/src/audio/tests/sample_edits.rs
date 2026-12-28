use super::*;
use kinewright_core::{AudioEdit, Operation, SampleGain};

mod frame_splits;
mod history;
mod spectral;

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
    put_recording(doc, at, source, 8009);
}

fn put_recording(doc: &mut Document, at: u64, source: std::ops::Range<u64>, decoded_frames: u64) {
    Operation::AddSampleAudio {
        track: TrackId(1),
        asset: AssetId(1),
        at,
        source,
        decoded_frames,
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
    assert_eq!(frames, 9600);
    let positioned =
        read_positioned_stereo(media.path(), None, 0..9601, &ExportCancellation::default())
            .unwrap();
    assert_eq!(positioned.source_frames, Some(9600));
    let pairs = positioned.samples.as_chunks::<2>().0;
    assert_eq!(pairs.len(), 9600);
    let prefix = 9583;
    assert_eq!(legacy.len(), 2 * 9600);
    check_pcm(&legacy[..2 * prefix], &positioned.samples[..2 * prefix]);
    assert!(legacy[2 * prefix..].iter().all(|&x| x == 0.0));
    for &[left, right] in &pairs[prefix..] {
        assert!(left * right < 0.0);
        assert_eq!(left.to_bits(), (-right).to_bits());
    }
    edit(
        &mut doc,
        1,
        AudioEdit::Convert {
            decoded_frames: frames,
        },
    );
    let converted = crate::export::mix_audio(&doc, &settings).unwrap();
    check_pcm(&converted, &positioned.samples);
    edit(&mut doc, 1, AudioEdit::Split { at: 3333 });
    let split = crate::export::mix_audio(&doc, &settings).unwrap();
    check_pcm(&split, &positioned.samples);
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

fn device_recording(seconds: u32) -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let pcm = (0..48_000 * seconds)
        .flat_map(|n| {
            let value = f32::from(u8::try_from(n % 239 + 1).unwrap()) / 512.0;
            [value, -value]
        })
        .collect::<Vec<_>>();
    let media = GeneratedMedia::from_bytes("device-split", "wav", &wav_f32(&pcm, 48_000, 2));
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].duration = TimeCode(25 * i64::from(seconds));
    (media, doc)
}

fn playback(doc: &Document, frame: i64, rate: u32) -> Vec<f32> {
    AudioMixer::open(doc, TimeCode(frame), rate, 2, None)
        .unwrap()
        .render_remaining()
        .unwrap()
}

fn check_device_split(at: u64, source: std::ops::Range<u64>, cut: u64, rate: u32, shaped: bool) {
    let (_recording, mut doc) = device_recording(1);
    put_recording(&mut doc, at, source, 48_000);
    if shaped {
        edit(
            &mut doc,
            1,
            AudioEdit::Shape {
                fade_in: 8_000,
                fade_out: 8_000,
                gain: vec![
                    SampleGain {
                        at: 0,
                        tenth_db: -100,
                    },
                    SampleGain {
                        at: 12_000,
                        tenth_db: 0,
                    },
                ],
            },
        );
    }
    compare_split(doc, cut, rate, &[0, 1, 2, 7, 8]);
}

fn compare_split(mut doc: Document, cut: u64, rate: u32, seeks: &[i64]) {
    let whole = playback(&doc, 0, rate);
    assert!(whole.iter().any(|&v| v > 0.1));
    let compare = |doc: &Document, frame| {
        let start = usize::try_from(frame_to_samples(TimeCode(frame), rate, doc.fps)).unwrap();
        let expected = &whole[2 * start..];
        let actual = playback(doc, frame, rate);
        assert_eq!(expected.len(), actual.len());
        for (i, (a, b)) in expected.iter().zip(&actual).enumerate() {
            assert_eq!(
                a.to_bits(),
                b.to_bits(),
                "{rate} Hz, cut {cut}, seek {frame}, sample {}, channel {}: {a} vs {b}",
                start + i / 2,
                i % 2
            );
        }
    };
    edit(&mut doc, 1, AudioEdit::Split { at: cut });
    for &frame in seeks {
        compare(&doc, frame);
    }
    edit(&mut doc, 1, AudioEdit::Join { right: ClipId(2) });
    compare(&doc, 0);
}

#[test]
fn device_split_preserves_the_source_at_44100() {
    check_device_split(1, 0..48_000, 12_002, 44_100, false);
}

#[test]
fn device_split_preserves_a_short_left_piece() {
    check_device_split(1, 0..48_000, 160, 44_100, false);
}

#[test]
fn device_split_preserves_the_rounded_picture_boundary_at_96000() {
    check_device_split(1, 0..48_000, 1601, 96_000, false);
}

#[test]
fn device_split_preserves_the_envelope_at_44100() {
    check_device_split(0, 0..48_000, 161, 44_100, true);
}

#[test]
fn device_split_preserves_offsets_at_all_rates() {
    for rate in [44_100, 48_000, 96_000] {
        check_device_split(311, 1_803..46_000, 3_203, rate, true);
        check_device_split(3_204, 19..46_000, 4_804, rate, true);
    }
}

#[test]
fn device_split_after_a_trim_and_move_keeps_the_fade_on_a_late_seek() {
    let (_recording, mut doc) = device_recording(2);
    put_recording(&mut doc, 0, 0..96_000, 96_000);
    edit(
        &mut doc,
        1,
        AudioEdit::Shape {
            fade_in: 72_000,
            fade_out: 24_000,
            gain: Vec::new(),
        },
    );
    edit(
        &mut doc,
        1,
        AudioEdit::Trim {
            source: 1803..96_000,
        },
    );
    edit(
        &mut doc,
        1,
        AudioEdit::Move {
            track: TrackId(1),
            at: 1,
        },
    );
    for rate in [44_100, 48_000, 96_000] {
        compare_split(doc.clone(), 64_064, rate, &[0, 39, 40, 41, 55]);
    }
}

#[test]
fn device_split_keeps_one_sample_pieces_around_an_impulse() {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.0; 8009 * 2];
    pcm[3200..3202].copy_from_slice(&[0.75, -0.5]);
    let media = GeneratedMedia::from_bytes("device-impulse", "wav", &wav_f32(&pcm, 48_000, 2));
    let mut whole = fixture(media.path(), true);
    put(&mut whole, 1598, 1597..1605);
    let mut split = whole.clone();
    for cut in (1599..1606).rev() {
        edit(&mut split, 1, AudioEdit::Split { at: cut });
    }
    for rate in [44_100, 48_000, 96_000] {
        let expected = playback(&whole, 0, rate);
        let start = usize::try_from(1598 * rate / 48_000).unwrap();
        let end = usize::try_from(1606 * rate / 48_000).unwrap();
        assert_eq!(expected.len(), 2 * end);
        assert!(expected[2 * start..].iter().any(|&v| v > 0.5));
        let actual = playback(&split, 0, rate);
        assert_eq!(actual.len(), 2 * end);
        assert_eq!(&actual[2 * start..], &expected[2 * start..], "{rate} Hz");
        let seek = usize::try_from(frame_to_samples(TimeCode(1), rate, whole.fps)).unwrap();
        assert_eq!(playback(&split, 1, rate), &expected[2 * seek..]);
    }
}

#[test]
fn device_interval_rounding_to_zero_does_not_add_a_picture_of_silence() {
    let (_recording, mut doc) = device_recording(1);
    put_recording(&mut doc, 0, 0..1, 48_000);
    assert!(playback(&doc, 0, 44_100).is_empty());
    assert_eq!(playback(&doc, 0, 48_000).len(), 2);
    assert_eq!(playback(&doc, 0, 96_000).len(), 4);
}

fn wrap_audio(doc: &mut Document, id: u64) {
    Operation::MakeComposite {
        composite: CompositeId(id),
        name: format!("Sound {id}"),
        clips: doc.tracks[0].clips.iter().map(|clip| clip.id).collect(),
    }
    .apply(doc)
    .unwrap();
}

fn unwrap_audio(doc: &mut Document) {
    Operation::BreakComposite {
        clips: vec![doc.tracks[0].clips[0].id],
    }
    .apply(doc)
    .unwrap();
}

fn native_recording() -> (GeneratedMedia, Vec<f32>) {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.0; 7350 * 2];
    for (at, value) in [
        (0, 0.25),
        (146, -0.75),
        (147, 0.125),
        (293, 0.375),
        (294, -0.625),
        (1763, -0.5),
        (1764, 0.25),
        (3527, 0.625),
        (3528, -0.25),
    ] {
        pcm[2 * at..2 * at + 2].copy_from_slice(&[value, -value]);
    }
    let media = GeneratedMedia::from_bytes("native-clock", "wav", &wav_f32(&pcm, 44_100, 2));
    (media, pcm)
}

fn check_pcm(played: &[f32], expected: &[f32]) {
    assert_eq!(played.len(), expected.len());
    for (i, (actual, wanted)) in played.iter().zip(expected).enumerate() {
        assert_eq!(
            actual.to_bits(),
            wanted.to_bits(),
            "sample {}, channel {} got {actual}, expected {wanted}",
            i / 2,
            i % 2
        );
    }
}

#[test]
fn device_source_trim_excludes_the_previous_impulse_and_keeps_the_tail() {
    let (media, pcm) = native_recording();
    let mut doc = fixture(media.path(), false);
    put_recording(&mut doc, 0, 1..321, 8000);
    edit(&mut doc, 1, AudioEdit::Trim { source: 160..320 });
    let mut expected = vec![0.0; 146 * 2];
    expected.extend_from_slice(&pcm[147 * 2..294 * 2]);
    check_pcm(&playback(&doc, 0, 44_100), &expected);
    edit(&mut doc, 1, AudioEdit::Split { at: 160 });
    check_pcm(&playback(&doc, 0, 44_100), &expected);
    edit(&mut doc, 1, AudioEdit::Join { right: ClipId(2) });
    check_pcm(&playback(&doc, 0, 44_100), &expected);
}

#[test]
fn device_source_move_keeps_both_native_boundaries_through_a_seek() {
    let (media, pcm) = native_recording();
    let mut doc = fixture(media.path(), true);
    put_recording(&mut doc, 0, 1920..3840, 8000);
    let expected = &pcm[1764 * 2..3528 * 2];
    check_pcm(&playback(&doc, 0, 44_100), expected);
    edit(
        &mut doc,
        1,
        AudioEdit::Move {
            track: TrackId(1),
            at: 1,
        },
    );
    check_pcm(&playback(&doc, 0, 44_100), expected);
    edit(&mut doc, 1, AudioEdit::Split { at: 1601 });
    check_pcm(&playback(&doc, 1, 44_100), &expected[1471 * 2..]);
    check_pcm(&playback(&doc, 0, 44_100), expected);
}

#[test]
fn device_nested_first_sample_survives_a_fractional_picture_start() {
    let (media, pcm) = native_recording();
    let mut doc = fixture(media.path(), false);
    put_recording(&mut doc, 1601, 0..1, 8000);
    let mut expected = vec![0.0; 1470 * 2];
    expected.extend_from_slice(&pcm[..2]);
    check_pcm(&playback(&doc, 0, 44_100), &expected);
    expected.resize(2942 * 2, 0.0);
    for id in 1..=2 {
        wrap_audio(&mut doc, id);
        check_pcm(&playback(&doc, 0, 44_100), &expected);
        check_pcm(&playback(&doc, 1, 44_100), &expected[1471 * 2..]);
    }
    unwrap_audio(&mut doc);
    check_pcm(&playback(&doc, 0, 44_100), &expected);
    unwrap_audio(&mut doc);
    check_pcm(&playback(&doc, 0, 44_100), &expected[..1471 * 2]);
}

#[test]
fn device_nested_long_picture_keeps_the_last_sample_on_both_mixes() {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.0; 8009 * 2];
    pcm[..2].copy_from_slice(&[0.25, -0.125]);
    pcm[3202..3204].copy_from_slice(&[0.5, -0.25]);
    pcm[3204..3206].copy_from_slice(&[-0.5, 0.25]);
    let media = GeneratedMedia::from_bytes("nested-tail", "wav", &wav_f32(&pcm, 48_000, 2));
    let mut doc = fixture(media.path(), true);
    put(&mut doc, 9609, 0..1602);
    let mut expected = vec![0.0; 9609 * 2];
    expected.extend_from_slice(&pcm[..3204]);
    let check = |doc: &Document| {
        assert_eq!(doc.duration, TimeCode(7));
        assert_eq!(doc.tracks[0].clips[0].timeline_start, TimeCode(6));
        check_pcm(&playback(doc, 0, 48_000), &expected);
        check_pcm(&playback(doc, 6, 48_000), &pcm[..3204]);
        check_pcm(
            &crate::export::mix_audio(doc, &parity_settings(doc.fps)).unwrap(),
            &expected,
        );
        let spans = crate::review_audio_spans(doc, TimeCode(6)..TimeCode(7)).unwrap();
        assert_eq!(spans.len(), 1);
        assert_eq!(spans[0].project_samples, 9609..11211);
        assert_eq!(spans[0].source_samples, 0..1602);
    };
    check(&doc);
    for id in 1..=2 {
        wrap_audio(&mut doc, id);
        check(&doc);
    }
    for _ in 0..2 {
        unwrap_audio(&mut doc);
        check(&doc);
    }
}

#[test]
fn device_nested_trim_keeps_a_fade_that_started_in_the_previous_picture() {
    crate::initialize_ffmpeg().unwrap();
    let media = GeneratedMedia::from_bytes(
        "nested-fade",
        "wav",
        &wav_f32(&vec![0.5; 7350 * 2], 44_100, 2),
    );
    let mut doc = fixture(media.path(), true);
    put_recording(&mut doc, 1600, 0..8, 8000);
    edit(
        &mut doc,
        1,
        AudioEdit::Shape {
            fade_in: 5,
            fade_out: 0,
            gain: vec![],
        },
    );
    edit(&mut doc, 1, AudioEdit::Trim { source: 1..8 });
    edit(&mut doc, 1, AudioEdit::Split { at: 1603 });
    let mut expected = vec![0.0; 1470 * 2];
    for sample in [0.0, 0.125, 0.25, 0.375, 0.5, 0.5, 0.5] {
        expected.extend([sample, sample]);
    }
    check_pcm(&playback(&doc, 0, 44_100), &expected);
    expected.resize(2942 * 2, 0.0);
    for id in 1..=2 {
        wrap_audio(&mut doc, id);
        check_pcm(&playback(&doc, 0, 44_100), &expected);
        check_pcm(&playback(&doc, 1, 44_100), &expected[1471 * 2..]);
    }
}

#[test]
fn device_nested_cropped_window_at_zero_excludes_both_outside_impulses() {
    let (media, pcm) = native_recording();
    let mut doc = fixture(media.path(), false);
    put_recording(&mut doc, 0, 0..160, 8000);
    put_recording(&mut doc, 1601, 160..320, 8000);
    put_recording(&mut doc, 3203, 320..480, 8000);
    wrap_audio(&mut doc, 1);
    Operation::DeleteClip {
        clip: doc.tracks[0].clips[0].id,
    }
    .apply(&mut doc)
    .unwrap();
    Operation::AddCompositeClip {
        track: TrackId(1),
        composite: CompositeId(1),
        at: TimeCode::ZERO,
        source: TimeCode(1)..TimeCode(2),
    }
    .apply(&mut doc)
    .unwrap();
    let mut expected = pcm[147 * 2..294 * 2].to_vec();
    expected.resize(1471 * 2, 0.0);
    check_pcm(&playback(&doc, 0, 44_100), &expected);
    unwrap_audio(&mut doc);
    check_pcm(&playback(&doc, 0, 44_100), &expected[..147 * 2]);
}

#[test]
fn device_source_fractional_edge_uses_only_samples_touching_the_selection() {
    let (media, pcm) = native_recording();
    // Both projects select 159 edit samples. Only the first fits 147 device samples.
    for (at, source, native) in [(1, 0..159, 0..147), (0, 1..160, 1..147)] {
        let mut doc = fixture(media.path(), false);
        put_recording(&mut doc, at, source, 8000);
        let expected = &pcm[2 * native.start..2 * native.end];
        check_pcm(&playback(&doc, 0, 44_100), expected);
        edit(&mut doc, 1, AudioEdit::Split { at: 80 });
        check_pcm(&playback(&doc, 0, 44_100), expected);
    }
}

#[test]
fn device_nested_empty_interval_stays_silent_when_the_local_clock_rounds_up() {
    let (media, _) = native_recording();
    let mut doc = fixture(media.path(), false);
    // 1612 and 1613 both round to 1481. Local 11 and 12 round to 10 and 11.
    put_recording(&mut doc, 1612, 0..1, 8000);
    check_pcm(&playback(&doc, 0, 44_100), &vec![0.0; 1481 * 2]);
    wrap_audio(&mut doc, 1);
    check_pcm(&playback(&doc, 0, 44_100), &vec![0.0; 2942 * 2]);
}

#[test]
fn device_nested_seek_at_96000_starts_on_the_second_channel_pair() {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.0; 16_000 * 2];
    pcm[..6].copy_from_slice(&[0.125, -0.25, 0.375, -0.5, -0.625, 0.75]);
    let media = GeneratedMedia::from_bytes("nested-double", "wav", &wav_f32(&pcm, 96_000, 2));
    let mut doc = fixture(media.path(), true);
    put_recording(&mut doc, 1601, 0..1, 8000);
    let mut expected = vec![0.0; 3202 * 2];
    expected.extend_from_slice(&pcm[..4]);
    check_pcm(&playback(&doc, 0, 96_000), &expected);
    expected.resize(6406 * 2, 0.0);
    for id in 1..=2 {
        wrap_audio(&mut doc, id);
        check_pcm(&playback(&doc, 0, 96_000), &expected);
        check_pcm(&playback(&doc, 1, 96_000), &expected[3203 * 2..]);
    }
}

#[test]
fn device_clock_grouping_either_side_of_a_cut_preserves_the_recording() {
    let (media, pcm) = native_recording();
    for selected in [1, 2] {
        let mut doc = fixture(media.path(), true);
        put_recording(&mut doc, 0, 1..3201, 8000);
        let whole = playback(&doc, 0, 44_100);
        edit(&mut doc, 1, AudioEdit::Split { at: 1601 });
        check_pcm(&playback(&doc, 0, 44_100), &whole);
        let mut clip = ClipId(selected);
        for id in 1..=2 {
            Operation::MakeComposite {
                composite: CompositeId(id),
                name: format!("Piece {id}"),
                clips: vec![clip],
            }
            .apply(&mut doc)
            .unwrap();
            clip = doc
                .tracks
                .iter()
                .flat_map(|track| &track.clips)
                .find(|c| c.content.composite() == Some(CompositeId(id)))
                .unwrap()
                .id;
            let mut expected = whole.clone();
            if selected == 2 {
                expected.resize(2942 * 2, 0.0);
            }
            check_pcm(&playback(&doc, 0, 44_100), &expected);
            check_pcm(&playback(&doc, 1, 44_100), &expected[1471 * 2..]);
        }
        for id in (1..=2).rev() {
            let shot = doc
                .tracks
                .iter()
                .flat_map(|track| &track.clips)
                .find(|c| c.content.composite() == Some(CompositeId(id)))
                .unwrap();
            Operation::BreakComposite {
                clips: vec![shot.id],
            }
            .apply(&mut doc)
            .unwrap();
        }
        check_pcm(&playback(&doc, 0, 44_100), &whole);
        check_pcm(&whole, &pcm[2..2941 * 2]);
    }
}

#[test]
fn device_clock_tail_trim_preserves_impulses_and_gain() {
    let (media, pcm) = native_recording();
    for shaped in [false, true] {
        let mut doc = fixture(media.path(), true);
        put_recording(&mut doc, 0, 1..162, 8000);
        if shaped {
            edit(
                &mut doc,
                1,
                AudioEdit::Shape {
                    fade_in: 4,
                    fade_out: 10,
                    gain: vec![],
                },
            );
        }
        let whole = playback(&doc, 0, 44_100);
        assert_eq!(whole.len(), 147 * 2);
        edit(&mut doc, 1, AudioEdit::Trim { source: 1..161 });
        check_pcm(&playback(&doc, 0, 44_100), &whole);
        if shaped {
            // Device samples 145 and 146 are edit samples 157 and 158.
            let a = -0.75 * (3.0 / 9.0);
            let b = 0.125 * (2.0 / 9.0);
            check_pcm(&whole[145 * 2..], &[a, -a, b, -b]);
        } else {
            check_pcm(&whole, &pcm[2..148 * 2]);
        }
        edit(&mut doc, 1, AudioEdit::Trim { source: 1..160 });
        check_pcm(&playback(&doc, 0, 44_100), &whole[..146 * 2]);
    }
}

fn mixed_shot(rate: u32, frame: i64, enabled: bool) -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let boundary = if rate == 96_000 { 3203 } else { 1471 };
    let frames = if rate == 96_000 { 16_000 } else { 7350 };
    let mut pcm = vec![0.0; frames * 2];
    pcm[..4].copy_from_slice(&[0.25, -0.5, -0.125, 0.375]);
    pcm[(boundary - 1) * 2..(boundary + 1) * 2].copy_from_slice(&[0.625, -0.25, -0.75, 0.5]);
    let media = GeneratedMedia::from_bytes("mixed-clock", "wav", &wav_f32(&pcm, rate, 2));
    let mut doc = fixture(media.path(), true);
    doc.media_pool[0].fps = doc.fps;
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(frame),
        source: TimeCode(0)..TimeCode(1),
    }
    .apply(&mut doc)
    .unwrap();
    put_recording(&mut doc, 3203, 0..1, 8000);
    doc.tracks[0].clips[1].enabled = enabled;
    (media, doc)
}

fn show_middle_frame(doc: &mut Document, at: i64) {
    wrap_audio(doc, 1);
    Operation::DeleteClip {
        clip: doc.tracks[0].clips[0].id,
    }
    .apply(doc)
    .unwrap();
    Operation::AddCompositeClip {
        track: TrackId(1),
        composite: CompositeId(1),
        at: TimeCode(at),
        source: TimeCode(1)..TimeCode(2),
    }
    .apply(doc)
    .unwrap();
}

fn check_cropped_mixed_shot(rate: u32, enabled: bool) {
    let (_media, mut doc) = mixed_shot(rate, 0, enabled);
    show_middle_frame(&mut doc, 1);
    let boundary = if rate == 96_000 { 3203 } else { 1471 };
    for depth in 1..=2 {
        if depth == 2 {
            wrap_audio(&mut doc, 2);
        }
        check_pcm(&playback(&doc, 0, rate), &vec![0.0; boundary * 4]);
        check_pcm(&playback(&doc, 1, rate), &vec![0.0; boundary * 2]);
    }
}

#[test]
fn device_clock_crop_omits_frame_zero_at_44100() {
    check_cropped_mixed_shot(44_100, true);
}

#[test]
fn device_clock_crop_omits_frame_zero_at_96000() {
    check_cropped_mixed_shot(96_000, true);
}

#[test]
fn device_clock_disabled_recording_cannot_extend_the_previous_frame() {
    for rate in [44_100, 96_000] {
        check_cropped_mixed_shot(rate, false);
    }
}

#[test]
fn device_clock_mixed_shot_preserves_both_placements_and_edges() {
    for enabled in [true, false] {
        let (_media, mut doc) = mixed_shot(96_000, 1, enabled);
        let mut expected = vec![0.0; 6408 * 2];
        expected[3203 * 2..3205 * 2].copy_from_slice(&[0.25, -0.5, -0.125, 0.375]);
        expected[6405 * 2..6406 * 2].copy_from_slice(&[0.625, -0.25]);
        if enabled {
            expected[6406 * 2..6408 * 2].copy_from_slice(&[0.25, -0.5, -0.125, 0.375]);
        }
        check_pcm(&playback(&doc, 0, 96_000), &expected);
        expected.resize(9609 * 2, 0.0);
        for id in 1..=2 {
            wrap_audio(&mut doc, id);
            check_pcm(&playback(&doc, 0, 96_000), &expected);
            check_pcm(&playback(&doc, 1, 96_000), &expected[3203 * 2..]);
            check_pcm(&playback(&doc, 2, 96_000), &expected[6406 * 2..]);
        }
    }
}

fn overlap_first_frame(doc: &mut Document) {
    doc.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Audio,
        name: None,
        sync_lock: true,
        clips: vec![],
    });
    edit(
        doc,
        2,
        AudioEdit::Move {
            track: TrackId(2),
            at: 1601,
        },
    );
}

#[test]
fn device_clock_a_muted_track_cannot_advance_a_frame_impulse() {
    let (_media, mut doc) = mixed_shot(96_000, 1, true);
    overlap_first_frame(&mut doc);
    doc.audio_mix.tracks.push(track_mix(2, 0, 0, true, false));
    let mut expected = vec![0.0; 6406 * 2];
    expected[3203 * 2..3205 * 2].copy_from_slice(&[0.25, -0.5, -0.125, 0.375]);
    expected[6405 * 2..6406 * 2].copy_from_slice(&[0.625, -0.25]);
    check_pcm(&playback(&doc, 0, 96_000), &expected);
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Two tracks".into(),
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut doc)
    .unwrap();
    check_pcm(&playback(&doc, 0, 96_000), &expected);
    check_pcm(&playback(&doc, 1, 96_000), &expected[3203 * 2..]);
}

#[test]
fn device_clock_every_44100_phase_partitions_the_same_source_window() {
    use kinewright_core::{ClipContent, SampleAudio};
    let fps = Rational::new(30_000, 1001).unwrap();
    let mut clip = audio_clip(1, 1, 0..1, 0);
    let frame = TimeCode(0)..TimeCode(1);
    let mut span = |at, source| {
        clip.content = ClipContent::SampleAudio(SampleAudio {
            at,
            source,
            decoded_frames: 320,
            settings: None,
        });
        AudioSampleSpan::for_run(&clip, &frame, fps, &frame, fps, 44_100)
    };
    // At 147/160 there are 160 distinct phases on each clock.
    for at in 0..160 {
        for source in 0..160 {
            let whole = span(at, source..source + 160);
            assert_eq!(whole.project_start, at * 147 / 160);
            assert_eq!(whole.project_end, whole.project_start + 147);
            assert_eq!(whole.source_end, whole.source_start + 147);
            for n in 0..160 {
                let part = span(at + n, source + n..source + n + 1);
                let first = (at + n) * 147 / 160;
                let last = (at + n + 1) * 147 / 160;
                assert_eq!((part.project_start, part.project_end), (first, last));
                if last != first {
                    let index = whole.source_start + (first - whole.project_start);
                    assert_eq!(
                        (part.source_start, part.source_end),
                        (index, index + 1),
                        "at {at}, source {source}, offset {n}"
                    );
                    assert!(index * 160 < (source + n + 1) * 147);
                    assert!((index + 1) * 160 > (source + n) * 147);
                }
            }
        }
    }
}

#[test]
fn device_clock_first_edit_sample_and_frame_fade_share_one_shot() {
    for with_recording in [false, true] {
        let (_media, mut doc) = mixed_shot(96_000, 1, true);
        let mut clips = vec![ClipId(1)];
        if with_recording {
            overlap_first_frame(&mut doc);
            clips.push(ClipId(2));
        } else {
            Operation::DeleteClip { clip: ClipId(2) }
                .apply(&mut doc)
                .unwrap();
        }
        let frame = &mut doc.tracks[0].clips[0];
        frame.source_range.end = TimeCode(2);
        frame.audio_fade_in_frames = TimeCode(2);
        doc.duration = TimeCode(3);
        let whole = playback(&doc, 0, 96_000);
        assert_eq!(whole.len(), 9609 * 2);
        if with_recording {
            check_pcm(&whole[3202 * 2..3204 * 2], &[0.25, -0.5, -0.125, 0.375]);
        } else {
            check_pcm(&whole[3202 * 2..3204 * 2], &[0.0; 4]);
        }
        assert!(whole[3204 * 2] < 0.0);
        assert!(whole[6405 * 2] > 0.3);
        for id in 1..=2 {
            Operation::MakeComposite {
                composite: CompositeId(id),
                name: format!("Frame fade {id}"),
                clips,
            }
            .apply(&mut doc)
            .unwrap();
            clips = doc
                .tracks
                .iter()
                .flat_map(|t| &t.clips)
                .map(|c| c.id)
                .collect();
            check_pcm(&playback(&doc, 0, 96_000), &whole);
            check_pcm(&playback(&doc, 1, 96_000), &whole[3203 * 2..]);
        }
    }
}

#[test]
fn device_clock_mixed_crop_preserves_a_recording_before_the_seek_boundary() {
    for (rate, at, first, seek, end) in [
        (44_100, 0, 0, 0, 1471),
        (44_100, 3, 4413, 4414, 5885),
        (96_000, 0, 0, 0, 3203),
        (96_000, 3, 9608, 9609, 12812),
    ] {
        let (_media, mut doc) = mixed_shot(rate, 0, true);
        put_recording(&mut doc, 1601, 0..2, 8000);
        show_middle_frame(&mut doc, at);
        let mut expected = vec![0.0; end * 2];
        expected[first * 2..first * 2 + 2].copy_from_slice(&[0.25, -0.5]);
        if rate == 96_000 || at == 3 {
            expected[first * 2 + 2..first * 2 + 4].copy_from_slice(&[-0.125, 0.375]);
        }
        check_pcm(&playback(&doc, 0, rate), &expected);
        wrap_audio(&mut doc, 2);
        check_pcm(&playback(&doc, 0, rate), &expected);
        check_pcm(&playback(&doc, at, rate), &expected[seek * 2..]);
    }
}
