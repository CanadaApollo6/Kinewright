//! Splitting a frame clip without moving either piece must not change its sound,
//! even when no source frame starts where the timeline is cut.
use super::*;

/// The sample pair that [`device_recording`] wrote at `at`.
fn recorded(at: u64) -> [f32; 2] {
    let value = f32::from(u8::try_from(at % 239 + 1).unwrap()) / 512.0;
    [value, -value]
}

fn frame_clip(
    source_fps: (u32, u32),
    fps: (u32, u32),
    at: i64,
    source: std::ops::Range<i64>,
) -> (GeneratedMedia, Document) {
    let (media, mut doc) = device_recording(4);
    doc.fps = Rational::new(fps.0, fps.1).unwrap();
    doc.media_pool[0].fps = Rational::new(source_fps.0, source_fps.1).unwrap();
    doc.media_pool[0].duration = TimeCode(i64::from(source_fps.0 / source_fps.1) * 4);
    Operation::AddClip {
        track: TrackId(1),
        asset: AssetId(1),
        at: TimeCode(at),
        source: TimeCode(source.start)..TimeCode(source.end),
    }
    .apply(&mut doc)
    .unwrap();
    doc.validate().unwrap();
    (media, doc)
}

/// Cut the last clip on the track, and return the piece on the right.
fn split_last(doc: &mut Document, at: i64) -> ClipId {
    let clips = doc.tracks[0].clips.len();
    let clip = doc.tracks[0].clips[clips - 1].id;
    Operation::SplitClip {
        clip,
        at: TimeCode(at),
    }
    .apply(doc)
    .unwrap();
    assert_eq!(doc.tracks[0].clips.len(), clips + 1);
    let right = &doc.tracks[0].clips[clips];
    assert_eq!(right.timeline_start, TimeCode(at));
    right.id
}

fn sample_at(doc: &Document, frame: i64, rate: u32) -> usize {
    usize::try_from(frame_to_samples(TimeCode(frame), rate, doc.fps)).unwrap()
}

/// Where `actual` leaves `expected`, or `None` when every bit is the same.
fn difference(actual: &[f32], expected: &[f32]) -> Option<String> {
    if actual.len() != expected.len() {
        return Some(format!(
            "{} samples instead of {}",
            actual.len() / 2,
            expected.len() / 2
        ));
    }
    let pairs = || {
        (actual.as_chunks::<2>().0.iter())
            .zip(expected.as_chunks::<2>().0)
            .enumerate()
            .filter(|(_, (a, b))| a.map(f32::to_bits) != b.map(f32::to_bits))
    };
    let (first, (got, wanted)) = pairs().next()?;
    let silent = pairs()
        .filter(|(_, (a, b))| a.iter().all(|&v| v == 0.0) && b.iter().any(|&v| v != 0.0))
        .count();
    Some(format!(
        "{} samples differ, {silent} of them silent, first {first}: {got:?} instead of {wanted:?}",
        pairs().count()
    ))
}

#[test]
fn frame_splits_between_source_frames_keep_every_sample() {
    let mut changed = Vec::new();
    for (source_fps, fps, at, source, cuts) in [
        ((24, 1), (30, 1), 0, 0..48, [6, 11, 16]),
        ((30, 1), (24, 1), 12, 10..50, [25, 26, 27]),
        ((30_000, 1001), (24_000, 1001), 5, 11..51, [10, 27, 28]),
        ((25, 1), (24_000, 1001), 7, 7..47, [8, 31, 40]),
    ] {
        let (_media, whole) = frame_clip(source_fps, fps, at, source.clone());
        let in_point = frame_to_samples(TimeCode(source.start), 48_000, whole.media_pool[0].fps);
        let mut edits = cuts.map(|cut| vec![cut]).to_vec();
        edits.push(cuts.to_vec());
        for rate in [48_000, 44_100] {
            let expected = playback(&whole, 0, rate);
            let start = sample_at(&whole, at, rate);
            assert!(expected[..2 * start].iter().all(|&v| v == 0.0));
            assert!(expected[2 * start..].iter().filter(|&&v| v == 0.0).count() < 64);
            if rate == 48_000 {
                let heard = expected.len() / 2 - start;
                let pcm = (in_point..).take(heard).flat_map(recorded);
                check_pcm(&expected[2 * start..], &pcm.collect::<Vec<_>>());
            }
            for cuts in &edits {
                let mut split = whole.clone();
                for &cut in cuts {
                    split_last(&mut split, cut);
                }
                let last = cuts[cuts.len() - 1];
                for seek in [0, cuts[0] - 1, last, last + 1] {
                    let expected = &expected[2 * sample_at(&whole, seek, rate)..];
                    if seek != 0 && cuts.len() == 1 {
                        check_pcm(&playback(&whole, seek, rate), expected);
                    }
                    if let Some(found) = difference(&playback(&split, seek, rate), expected) {
                        changed.push(format!(
                            "{source_fps:?} on {fps:?}, {rate} Hz, cut at {cuts:?}, from {seek}: {found}"
                        ));
                    }
                }
                if rate == 48_000 {
                    let exported =
                        crate::export::mix_audio(&split, &parity_settings(split.fps)).unwrap();
                    if let Some(found) = difference(&exported, &expected) {
                        changed.push(format!(
                            "{source_fps:?} on {fps:?}, export, cut at {cuts:?}: {found}"
                        ));
                    }
                }
            }
        }
    }
    assert!(
        changed.is_empty(),
        "{} mixes changed:\n{}",
        changed.len(),
        changed.join("\n")
    );
}

#[test]
fn frame_split_pieces_keep_a_deliberate_skip_or_gap() {
    let (_media, whole) = frame_clip((30, 1), (24, 1), 12, 10..100);
    // Project frame 48 is 36 frames in, exactly where source frame 55 starts.
    let (cut, source_cut) = (48, 55);
    let mut split = whole.clone();
    let right = split_last(&mut split, cut);
    for rate in [48_000, 44_100] {
        let expected = playback(&whole, 0, rate);
        for seek in [0, cut, cut + 1] {
            check_pcm(
                &playback(&split, seek, rate),
                &expected[2 * sample_at(&whole, seek, rate)..],
            );
        }
    }
    let expected = playback(&whole, 0, 48_000);
    let edge = sample_at(&whole, cut, 48_000);
    let from_source = |frame: i64| {
        let first = u64::try_from(frame).unwrap() * 1600;
        (first..first + 36 * 2000)
            .flat_map(recorded)
            .collect::<Vec<_>>()
    };

    // One source frame is the smallest skip an editor can ask for.
    for skipped in [1, 10] {
        let mut doc = split.clone();
        Operation::SlipClip {
            clip: right,
            new_source_in: TimeCode(source_cut + skipped),
        }
        .apply(&mut doc)
        .unwrap();
        let after = from_source(source_cut + skipped);
        assert!(difference(&after, &expected[2 * edge..]).is_some());
        let played = playback(&doc, 0, 48_000);
        check_pcm(&played[..2 * edge], &expected[..2 * edge]);
        check_pcm(&played[2 * edge..], &after);
        check_pcm(&playback(&doc, cut, 48_000), &after);
    }

    // The same for a gap of one project frame, here and between source frames.
    for (cut, exact) in [(cut, true), (49, false)] {
        let mut doc = whole.clone();
        let right = split_last(&mut doc, cut);
        Operation::MoveClip {
            clip: right,
            to_track: TrackId(1),
            to: TimeCode(cut + 1),
        }
        .apply(&mut doc)
        .unwrap();
        for rate in [48_000, 44_100] {
            let played = playback(&doc, 0, rate);
            let gap = sample_at(&doc, cut, rate)..sample_at(&doc, cut + 1, rate);
            assert!(gap.len() >= 1837);
            assert!(
                played[2 * gap.start..2 * gap.end].iter().all(|&v| v == 0.0),
                "the gap at frame {cut} was filled at {rate} Hz"
            );
            assert!(
                played[2 * gap.end..2 * gap.end + 64]
                    .iter()
                    .all(|&v| v != 0.0)
            );
            if exact && rate == 48_000 {
                check_pcm(&played[..2 * gap.start], &expected[..2 * gap.start]);
                check_pcm(&played[2 * gap.end..], &from_source(source_cut));
            }
        }
    }
}

#[test]
fn a_split_at_or_inside_a_keyed_mute_preserves_the_recording() {
    use kinewright_core::{AutomationCurve, Keyframe, KeyframeInterpolation};
    let (_media, mut whole) = frame_clip((30, 1), (24, 1), 0, 0..106);
    whole.tracks[0].clips[0].enabled_curve = Some(Box::new(AutomationCurve {
        motion: None,
        keyframes: [(0, 1), (37, 0), (40, 1)]
            .into_iter()
            .map(|(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation: KeyframeInterpolation::Hold,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
    }));
    whole.validate().unwrap();
    let expected = playback(&whole, 0, 48_000);
    assert!(expected[2 * 74_000..2 * 80_000].iter().all(|&v| v == 0.0));
    assert_eq!(&expected[2 * 80_000..2 * 80_000 + 2], &recorded(80_000));
    for cuts in [&[37][..], &[38], &[37, 38], &[40]] {
        let mut split = whole.clone();
        for &at in cuts {
            split_last(&mut split, at);
        }
        split.validate().unwrap();
        check_pcm(&playback(&split, 0, 48_000), &expected);
    }
}
