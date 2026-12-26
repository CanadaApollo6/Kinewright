use super::*;

mod buses;
mod edges;
mod nesting;

fn limiter() -> Vec<Effect> {
    vec![audio_effect(
        1,
        "audio_true_peak_limiter",
        &[
            ("ceiling_tenth_db", -60),
            ("lookahead_milliseconds", 5),
            ("release_milliseconds", 50),
            ("true_peak", 0),
        ],
    )]
}

fn limited_recording(rate: u32, loud: std::ops::Range<usize>) -> (GeneratedMedia, Document) {
    limited_take(rate, loud, 16_016)
}

fn limited_take(rate: u32, loud: std::ops::Range<usize>, end: u64) -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.25; usize::try_from(rate).unwrap() * 2];
    pcm[2 * loud.start..2 * loud.end].fill(1.0);
    let media = GeneratedMedia::from_bytes("shot-release", "wav", &wav_f32(&pcm, rate, 2));
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].duration = TimeCode(25);
    put_recording(&mut doc, 0, 0..end, 48_000);
    wrap_audio(&mut doc, 1);
    doc.composites[0].audio_mix.master.effects = limiter();
    doc.validate().unwrap();
    (media, doc)
}

fn split_shot(doc: &mut Document, at: i64) {
    Operation::SplitClip {
        clip: doc.tracks[0].clips[0].id,
        at: TimeCode(at),
    }
    .apply(doc)
    .unwrap();
}

fn check_seeks(doc: &Document, rate: u32, whole: &[f32], frames: &[i64]) {
    for &frame in frames {
        let start = usize::try_from(frame_to_samples(TimeCode(frame), rate, doc.fps)).unwrap();
        check_pcm(&playback(doc, frame, rate), &whole[2 * start..]);
    }
}

fn check_release(rate: u32, cut: usize) {
    let (_media, mut doc) = limited_recording(rate, 0..cut);
    let whole = playback(&doc, 0, rate);
    assert!((0.12..0.13).contains(&whole[2 * cut]));
    split_shot(&mut doc, 2);
    check_seeks(&doc, rate, &whole, &[0, 2, 3]);
}

#[test]
fn a_fade_before_project_zero_reaches_the_shot_detector() {
    let (_file, mut reference) = limited_recording(48_000, 0..3000);
    let dry = reference.clone();
    Operation::EditSampleAudio {
        clip: reference.composites[0].tracks[0].clips[0].id,
        edit: AudioEdit::Shape {
            fade_in: 8050,
            fade_out: 0,
            gain: Vec::new(),
        },
    }
    .inside(CompositeId(1))
    .apply(&mut reference)
    .unwrap();
    let mut cut = reference.clone();
    Operation::DeleteClip {
        clip: cut.tracks[0].clips[0].id,
    }
    .apply(&mut cut)
    .unwrap();
    Operation::AddCompositeClip {
        track: TrackId(1),
        composite: CompositeId(1),
        at: TimeCode::ZERO,
        source: TimeCode(5)..TimeCode(10),
    }
    .apply(&mut cut)
    .unwrap();
    cut.validate().unwrap();
    for rate in [48_000, 96_000, 44_100] {
        // This edit moves the child origin to -8008 on the 48 kHz timeline.
        // Project zero is -floor(-8008 * rate / 48000) device pairs later.
        let from = usize::try_from((8008 * u64::from(rate)).div_ceil(48_000)).unwrap() * 2;
        let whole = playback(&reference, 0, rate);
        let plain = playback(&dry, 0, rate);
        let actual = playback(&cut, 0, rate);
        eprintln!(
            "{rate} Hz, faded {}, dry {}, trimmed {}",
            whole[from], plain[from], actual[0]
        );
        assert!(whole[from] > plain[from] + 0.01);
        check_pcm(&actual[..2048], &whole[from..from + 2048]);
        check_seeks(&cut, rate, &actual, &[1, 3]);
    }
}

#[test]
fn split_keeps_the_limiter_release_at_44100() {
    check_release(44_100, 2942);
}

#[test]
fn split_keeps_the_limiters_lookahead_before_the_cut() {
    let (_media, mut doc) = limited_recording(44_100, 2942..3200);
    let whole = playback(&doc, 0, 44_100);
    assert!(whole[2 * 2941] < 0.15);
    split_shot(&mut doc, 2);
    check_seeks(&doc, 44_100, &whole, &[0, 1, 2]);
}

fn check_tail(rate: u32, impulse: usize) {
    crate::initialize_ffmpeg().unwrap();
    let mut pcm = vec![0.0; usize::try_from(rate).unwrap() * 2];
    pcm[2 * impulse..2 * impulse + 2].copy_from_slice(&[0.75, -0.5]);
    let media = GeneratedMedia::from_bytes("shot-eq", "wav", &wav_f32(&pcm, rate, 2));
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[0].duration = TimeCode(30);
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode::ZERO,
        source: TimeCode(0)..TimeCode(5),
    }
    .apply(&mut doc)
    .unwrap();
    put_recording(&mut doc, 8008, 0..8008, 48000);
    doc.tracks[0].clips[1].enabled = false;
    wrap_audio(&mut doc, 1);
    doc.composites[0].audio_mix.master.effects =
        vec![audio_effect(1, "audio_eq", &[("low_gain_tenth_db", -240)])];
    doc.validate().unwrap();
    let mut expected = playback(&doc, 0, rate);
    let cut = 2 * (impulse + 1);
    assert!(expected[cut].abs() > 0.001);
    expected[..cut].fill(0.0);
    Operation::TrimClip {
        clip: doc.tracks[0].clips[0].id,
        new_source: TimeCode(5)..TimeCode(10),
    }
    .apply(&mut doc)
    .unwrap();
    check_seeks(&doc, rate, &expected, &[0, 5]);
    wrap_audio(&mut doc, 2);
    check_seeks(&doc, rate, &expected, &[0, 5]);
}

#[test]
fn trim_keeps_the_previous_clips_eq_tail_at_44100() {
    check_tail(44_100, 7356);
}

#[test]
fn trim_keeps_the_previous_clips_eq_tail_at_96000() {
    check_tail(96_000, 16015);
}

#[test]
fn effects_keep_their_history_on_the_edit_clock() {
    check_release(48_000, 3203);
    check_tail(48_000, 8007);
}

#[test]
fn nested_cuts_preserve_release_and_lookahead_across_a_fractional_boundary() {
    let (_media, mut doc) = limited_recording(44_100, 0..4413);
    let whole = playback(&doc, 0, 44_100);
    split_shot(&mut doc, 2);
    wrap_audio(&mut doc, 2);
    split_shot(&mut doc, 3);
    wrap_audio(&mut doc, 3);
    split_shot(&mut doc, 4);
    check_seeks(&doc, 44_100, &whole, &[0, 1, 2, 3, 4, 5]);
}

#[test]
fn effect_context_excludes_dry_impulses_on_both_sides_of_the_crop() {
    for rate in [44_100, 96_000] {
        let (_media, mut doc) = mixed_shot(rate, 0, true);
        edit(
            &mut doc,
            2,
            AudioEdit::Move {
                track: TrackId(1),
                at: 4804,
            },
        );
        wrap_audio(&mut doc, 1);
        doc.composites[0].audio_mix.master.effects = vec![audio_effect(
            2,
            "audio_true_peak_limiter",
            &[
                ("ceiling_tenth_db", 0),
                ("lookahead_milliseconds", 5),
                ("true_peak", 0),
            ],
        )];
        Operation::TrimClip {
            clip: doc.tracks[0].clips[0].id,
            new_source: TimeCode(1)..TimeCode(3),
        }
        .apply(&mut doc)
        .unwrap();
        let end = if rate == 44_100 { 4414 } else { 9609 };
        let expected = vec![0.0; 2 * end];
        check_seeks(&doc, rate, &expected, &[0, 1, 2]);
        wrap_audio(&mut doc, 2);
        check_seeks(&doc, rate, &expected, &[0, 1, 2]);
    }
}

#[test]
fn frame_eq_tail_starts_after_the_recording_clock_at_a_fractional_cut() {
    let (_media, mut doc) = mixed_shot(96_000, 0, true);
    wrap_audio(&mut doc, 1);
    doc.composites[0].audio_mix.master.effects =
        vec![audio_effect(2, "audio_eq", &[("low_gain_tenth_db", -240)])];
    let whole = playback(&doc, 0, 96_000);
    assert!(whole[2 * 3203].abs() > 0.001);
    let mut expected = whole[..2 * 6406].to_vec();
    expected[..2 * 3203].fill(0.0);
    Operation::TrimClip {
        clip: doc.tracks[0].clips[0].id,
        new_source: TimeCode(1)..TimeCode(2),
    }
    .apply(&mut doc)
    .unwrap();
    check_seeks(&doc, 96_000, &expected, &[0, 1]);
}

#[test]
fn a_split_keeps_one_limiter_for_two_signals_on_the_same_sample() {
    let (_media, mut doc) = mixed_shot(96_000, 0, true);
    doc.audio_mix = AudioMix::default();
    overlap_first_frame(&mut doc);
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Shared limiter".into(),
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut doc)
    .unwrap();
    let dry = playback(&doc, 0, 96_000);
    check_pcm(&dry[3202 * 2..3203 * 2], &[0.875, -0.75]);
    doc.composites[0].audio_mix.master.effects = limiter();
    let whole = playback(&doc, 0, 96_000);
    let ceiling = 10.0_f32.powf(-6.0 / 20.0);
    assert!((whole[3202 * 2] - ceiling).abs() < 1e-6);
    assert!((whole[3202 * 2 + 1] + 0.75 * ceiling / 0.875).abs() < 1e-6);
    for gain in [0, -60] {
        doc.tracks[0].clips[0].audio_gain_tenth_db = gain;
        let expected = playback(&doc, 0, 96_000);
        for nested in [false, true] {
            let mut cut = doc.clone();
            if nested {
                wrap_audio(&mut cut, 2);
            }
            split_shot(&mut cut, 1);
            check_seeks(&cut, 96_000, &expected, &[0, 1]);
        }
    }
}

// At 30000/1001 fps the recording starts at floor(1601 * rate / 48000).
// The frame clip starts at floor(1001 * rate / 30000), one sample later.
const CUT_44100: (u32, usize, usize) = (44_100, 1470, 1471);
const CUT_96000: (u32, usize, usize) = (96_000, 3202, 3203);

fn unwrapped_bed(
    rate: u32,
    frame_bed: bool,
    burst: std::ops::Range<usize>,
) -> (GeneratedMedia, Document) {
    crate::initialize_ffmpeg().unwrap();
    let half = usize::try_from(rate).unwrap() / 2;
    let mut pcm = vec![0.0; half * 4];
    let (frames, recording) = pcm.split_at_mut(half * 2);
    let (bed, loud) = if frame_bed {
        (frames, recording)
    } else {
        (recording, frames)
    };
    bed.as_chunks_mut::<2>().0.fill([0.25, -0.125]);
    loud.as_chunks_mut::<2>().0[burst].fill([0.75, -0.375]);
    let media = GeneratedMedia::from_bytes("mixed-release", "wav", &wav_f32(&pcm, rate, 2));
    let mut doc = fixture(media.path(), false);
    doc.media_pool[0].fps = doc.fps;
    doc.media_pool[0].duration = TimeCode(30);
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode::ZERO,
        source: TimeCode(0)..TimeCode(2),
    }
    .apply(&mut doc)
    .unwrap();
    doc.tracks.push(Track {
        id: TrackId(2),
        kind: TrackKind::Audio,
        name: None,
        sync_lock: true,
        clips: vec![],
    });
    let duration = if frame_bed { 1599 } else { 3203 };
    Operation::AddSampleAudio {
        track: TrackId(2),
        asset: AssetId(1),
        at: 0,
        source: 24000..24000 + duration,
        decoded_frames: 48000,
    }
    .apply(&mut doc)
    .unwrap();
    (media, doc)
}

fn mixed_bed(
    rate: u32,
    frame_bed: bool,
    burst: std::ops::Range<usize>,
) -> (GeneratedMedia, Document) {
    let (media, mut doc) = unwrapped_bed(rate, frame_bed, burst);
    Operation::MakeComposite {
        composite: CompositeId(1),
        name: "Mixed release".into(),
        clips: vec![ClipId(1), ClipId(2)],
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    (media, doc)
}

fn trim(doc: &mut Document, start: i64, end: i64) {
    Operation::TrimClip {
        clip: doc.tracks[0].clips[0].id,
        new_source: TimeCode(start)..TimeCode(end),
    }
    .apply(doc)
    .unwrap();
}

fn check_mixed_release((rate, edge, frame): (u32, usize, usize), frame_bed: bool) {
    let loud_end = usize::try_from(1599 * rate / 48_000).unwrap();
    let (_media, doc) = mixed_bed(rate, frame_bed, 0..loud_end);
    let dry = playback(&doc, 0, rate);
    check_pcm(&dry[..2], &[1.0, -0.5]);
    check_pcm(&dry[2 * edge..2 * frame], &[0.25, -0.125]);
    let mut right = doc.clone();
    trim(&mut right, 1, 2);
    let dry_right = playback(&right, 0, rate);
    let first = if frame_bed { frame } else { edge };
    check_pcm(&dry_right[..2 * first], &vec![0.0; 2 * first]);
    check_pcm(&dry_right[2 * first..], &dry[2 * first..]);

    for (nested, limiter_index) in [(false, 0), (true, 0), (true, 1)] {
        let mut doc = doc.clone();
        if nested {
            wrap_audio(&mut doc, 2);
        }
        doc.composites[limiter_index].audio_mix.master.effects = limiter();
        let whole = playback(&doc, 0, rate);
        assert!((0.12..0.13).contains(&whole[2 * edge]));
        assert_eq!(whole[2 * edge + 1], -0.5 * whole[2 * edge]);
        let mut right = doc.clone();
        trim(&mut right, 1, 2);
        let mut expected = whole.clone();
        expected[..2 * first].fill(0.0);
        check_seeks(&right, rate, &expected, &[0, 1]);
        if frame_bed {
            let mut left = doc.clone();
            trim(&mut left, 0, 1);
            check_seeks(&left, rate, &whole[..2 * frame], &[0]);
        }
    }
}

#[test]
fn frame_bed_keeps_release_at_the_end_of_the_crop_at_44100() {
    check_mixed_release(CUT_44100, true);
}

#[test]
fn frame_bed_keeps_release_at_the_end_of_the_crop_at_96000() {
    check_mixed_release(CUT_96000, true);
}

#[test]
fn recording_keeps_release_at_the_start_of_the_crop_at_44100() {
    check_mixed_release(CUT_44100, false);
}

#[test]
fn recording_keeps_release_at_the_start_of_the_crop_at_96000() {
    check_mixed_release(CUT_96000, false);
}

#[test]
fn the_first_recording_sample_uses_frame_lookahead_but_excludes_the_previous_frame() {
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        let (_reference, mut reference) = mixed_bed(rate, false, frame..frame + 128);
        let (_media, mut doc) = mixed_bed(rate, false, edge..frame + 128);
        reference.composites[0].audio_mix.master.effects = limiter();
        doc.composites[0].audio_mix.master.effects = limiter();
        let mut expected = playback(&doc, 0, rate);
        assert!(expected[2 * edge] > 0.49);
        let quiet = playback(&reference, 0, rate);
        assert!((0.12..0.13).contains(&quiet[2 * edge]));
        expected[..2 * edge].fill(0.0);
        expected[2 * edge..2 * frame].copy_from_slice(&quiet[2 * edge..2 * frame]);
        trim(&mut doc, 1, 2);
        check_seeks(&doc, rate, &expected, &[0, 1]);
    }
}

#[test]
fn a_disabled_or_muted_recording_cannot_advance_the_frame_eq_tail() {
    for (rate, edge, frame) in [CUT_44100, CUT_96000] {
        let (_media, doc) = mixed_bed(rate, false, edge - 1..edge);
        for (outer, muted) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut cut = doc.clone();
            let shot = &mut cut.composites[0];
            if muted {
                let track = shot.tracks[1].id;
                shot.audio_mix
                    .tracks
                    .push(track_mix(track.0, 0, 0, true, false));
            } else {
                shot.tracks[1].clips[0].enabled = false;
            }
            if outer {
                wrap_audio(&mut cut, 2);
            }
            cut.composites[usize::from(outer)].audio_mix.master.effects =
                vec![audio_effect(1, "audio_eq", &[("low_gain_tenth_db", -240)])];
            let mut expected = playback(&cut, 0, rate);
            assert!(expected[2 * edge].abs() > 0.001);
            assert!(expected[2 * frame].abs() > 0.001);
            expected[..2 * frame].fill(0.0);
            trim(&mut cut, 1, 2);
            check_seeks(&cut, rate, &expected, &[0, 1]);
        }
    }
}

#[test]
fn repaired_preroll_drives_the_limiter_in_a_trimmed_shot_at_zero() {
    let (_file, dry) = limited_recording(48_000, 0..6000);
    let (_long, extended) = limited_take(48_000, 0..6000, 17_618);
    let reference = repair_burst(&extended);
    check_repaired_preroll(&dry, &reference);
    check_repaired_preroll(&extended, &reference);
}

fn repair_burst(dry: &Document) -> Document {
    let mut repaired = dry.clone();
    Operation::EditSampleAudio {
        clip: repaired.composites[0].tracks[0].clips[0].id,
        edit: AudioEdit::SpectralRepair {
            repair: Some(kinewright_core::SpectralCorrection {
                frames: 0..7201,
                band_hz: 0..24_000,
                attenuation_tenth_db: 300,
                enabled: true,
            }),
        },
    }
    .inside(CompositeId(1))
    .apply(&mut repaired)
    .unwrap();
    repaired
}

fn check_repaired_preroll(dry: &Document, extended: &Document) {
    let mut cut = repair_burst(dry);

    Operation::DeleteClip {
        clip: cut.tracks[0].clips[0].id,
    }
    .apply(&mut cut)
    .unwrap();
    Operation::AddCompositeClip {
        track: TrackId(1),
        composite: CompositeId(1),
        at: TimeCode::ZERO,
        source: TimeCode(5)..TimeCode(10),
    }
    .apply(&mut cut)
    .unwrap();
    cut.validate().unwrap();
    for rate in [48_000, 96_000, 44_100] {
        // The trim places the shot at -8008 edit samples. Its projected
        // origin rounds down, including at 44.1 kHz.
        let from = usize::try_from((8008 * u64::from(rate)).div_ceil(48_000)).unwrap() * 2;
        // At 44.1 kHz the suffix of ten pictures is one pair shorter
        // than the five-picture cut. A longer source supplies that pair.
        let pairs = usize::try_from(5 * 1001 * u64::from(rate) / 30_000).unwrap();
        let reference = playback(extended, 0, rate);
        let baseline = playback(dry, 0, rate);
        let actual = playback(&cut, 0, rate);
        eprintln!(
            "{rate} Hz, first sample with repair {}, without {}, trimmed {}",
            reference[from], baseline[from], actual[0]
        );
        assert!(reference[from] > baseline[from] + 0.03);
        assert_eq!(actual.len(), pairs * 2);
        check_pcm(&actual, &reference[from..from + pairs * 2]);
        check_seeks(&cut, rate, &actual, &[1, 3]);
    }
}
