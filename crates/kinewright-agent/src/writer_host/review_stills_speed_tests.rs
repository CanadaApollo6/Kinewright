//! MO4: the source time a stretch of a ramped clip shows.
use super::source_span;
use kinewright_core::{
    AutomationCurve, Clip, ClipContent, ClipId, FrameSampling, Keyframe, KeyframeInterpolation,
    Rational, TimeCode, TimeRemap,
};

/// A clip of `duration` frames that plays from the start of its source at
/// twice its speed.
fn doubled(duration: i64) -> Clip {
    let key = |at: i64| Keyframe {
        at: TimeCode(at),
        value: at * 2_000,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let remap = TimeRemap {
        fractions: None,
        curve: AutomationCurve {
            keyframes: vec![key(0), key(100)],
            motion: None,
        },
        duration: TimeCode(duration),
        sampling: FrameSampling::Nearest,
    };
    let range = remap.source_range(None).unwrap();
    let mut clip = Clip::showing(ClipId(1), ClipContent::Media, range, TimeCode(1));
    clip.time_remap = Some(Box::new(remap));
    clip
}

#[test]
fn the_whole_of_a_ramped_clip_maps_to_what_it_shows() {
    let fps = Rational::new(30, 1).unwrap();
    // A clip from frame 1 to 3 starts at 33,333 microseconds and ends at
    // 100,000: a hair more than two frames.
    assert_eq!(
        source_span(&doubled(2), (0, 66_667), fps, fps),
        Some((0, 100_000))
    );
    for start in 0_u64..40 {
        for duration in 1_u64..40 {
            let at = |frame: u64| frame * 1_000_000 / 30;
            let clip = doubled(i64::try_from(duration).unwrap());
            let length = at(start + duration) - at(start);
            let end = u64::try_from(clip.source_range.end.0).unwrap();
            assert_eq!(
                source_span(&clip, (0, length), fps, fps),
                Some((0, at(end))),
                "{duration} frames from {start}"
            );
            // A stretch that starts in the hair past the end is its last frame.
            assert_eq!(
                source_span(&clip, (at(duration) + 1, at(duration) + 2), fps, fps),
                Some((at(end - 1), at(end)))
            );
        }
    }
}

#[test]
fn reviewing_only_the_rounded_last_frame_uses_the_picture_that_plays() {
    let fps = Rational::new(25, 1).unwrap();
    let micros = |frame: u64| frame * 40_000;
    for sampling in [FrameSampling::Nearest, FrameSampling::Blend] {
        let mut clip = doubled(2);
        let remap = clip.time_remap.as_mut().unwrap();
        remap.sampling = sampling;
        remap.curve.keyframes[0].value = 98_500;
        remap.curve.keyframes[1].at = TimeCode(1);
        remap.curve.keyframes[1].value = 100_999;
        clip.source_range = remap.source_range(Some(TimeCode(100))).unwrap();
        assert_eq!(clip.source_range, TimeCode(98)..TimeCode(100));
        for (start, end, first, past) in [
            (1, 2, 99, 100),
            (
                0,
                1,
                98,
                if sampling == FrameSampling::Blend {
                    100
                } else {
                    99
                },
            ),
            (0, 2, 98, 100),
        ] {
            assert_eq!(
                source_span(&clip, (micros(start), micros(end)), fps, fps),
                Some((micros(first), micros(past))),
                "{sampling:?} on {start}..{end}"
            );
        }
    }
}
