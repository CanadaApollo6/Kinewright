use kinewright_core::{Rational, TimeCode};
use std::ops::Range;

/// Convert an audio-device sample-frame position to a project frame.
///
/// All math stays integral; the result is floored so video never runs ahead of audio.
#[must_use]
pub fn samples_to_frame(samples: u64, sample_rate: u32, fps: Rational) -> TimeCode {
    if sample_rate == 0 {
        return TimeCode::ZERO;
    }
    let numerator = u128::from(samples).saturating_mul(u128::from(fps.numerator()));
    let denominator = u128::from(sample_rate).saturating_mul(u128::from(fps.denominator()));
    let frames = numerator / denominator;
    TimeCode(i64::try_from(frames).unwrap_or(i64::MAX))
}

/// Convert a project-frame boundary to an audio-device sample-frame boundary.
#[must_use]
pub fn frame_to_samples(frame: TimeCode, sample_rate: u32, fps: Rational) -> u64 {
    if frame.0 <= 0 || sample_rate == 0 {
        return 0;
    }
    let numerator = u128::try_from(frame.0)
        .unwrap_or_default()
        .saturating_mul(u128::from(sample_rate))
        .saturating_mul(u128::from(fps.denominator()));
    let samples = numerator / u128::from(fps.numerator());
    u64::try_from(samples).unwrap_or(u64::MAX)
}

/// The half-open range of picture frames touched by a range of sample frames.
/// Each picture owns the samples between consecutive [`frame_to_samples`]
/// boundaries. At fractional rates that can include a sample just before
/// the picture's nominal timestamp. A zero sample rate gives an empty range.
#[must_use]
pub fn frames_covering_samples(
    samples: &Range<u64>,
    sample_rate: u32,
    fps: Rational,
) -> Range<TimeCode> {
    if sample_rate == 0 {
        return TimeCode::ZERO..TimeCode::ZERO;
    }
    let first_boundary_at_or_after = |sample: u128| {
        (sample * u128::from(fps.numerator()))
            .div_ceil(u128::from(sample_rate) * u128::from(fps.denominator()))
    };
    let frame = |index| TimeCode(i64::try_from(index).unwrap_or(i64::MAX));
    let start = frame(first_boundary_at_or_after(u128::from(samples.start) + 1) - 1);
    if samples.is_empty() {
        return start..start;
    }
    start..frame(first_boundary_at_or_after(u128::from(samples.end)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_clock_maps_ntsc_without_float_drift() {
        let fps = Rational::new(30_000, 1_001).unwrap();
        assert_eq!(frame_to_samples(TimeCode(30_000), 48_000, fps), 48_048_000);
        assert_eq!(samples_to_frame(48_048_000, 48_000, fps), TimeCode(30_000));
    }

    #[test]
    fn video_position_is_floored_to_avoid_leading_audio() {
        let fps = Rational::new(30, 1).unwrap();
        assert_eq!(samples_to_frame(1_599, 48_000, fps), TimeCode(0));
        assert_eq!(samples_to_frame(1_600, 48_000, fps), TimeCode(1));
    }

    #[test]
    fn a_sample_at_a_rounded_boundary_belongs_to_the_new_picture() {
        let fps = Rational::new(30_000, 1_001).unwrap();
        let frames = |samples| frames_covering_samples(&samples, 48_000, fps);
        assert_eq!(samples_to_frame(1_601, 48_000, fps), TimeCode(0));
        assert_eq!(frames(1_601..3_203), TimeCode(1)..TimeCode(2));
        assert_eq!(frames(1_600..1_602), TimeCode(0)..TimeCode(2));
        assert!(frames(1_602..1_602).is_empty());
    }
}
