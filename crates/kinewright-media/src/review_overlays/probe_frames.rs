//! Which frames of a cue show the most of an overlay.
use std::ops::Range;

/// How far apart two scores must be to differ.
const TIE: f32 = 1e-4;

/// The first and the last of the most visible frames, for the probes before
/// and after the cue. `score` tells how much of the overlay a frame shows, from
/// 0 to 1, and may be costly.
///
/// The choice is that of [`Choice::see`] over every frame in order, though
/// most frames are not looked at. A score is never over 1, so once the first
/// choice is within a tie of 1 nothing can replace it. In the same way a frame
/// within a tie of 1 always becomes the last choice, whatever came before it,
/// so the frames before the last such one do not matter.
pub(super) fn most_visible<E>(
    frames: Range<u64>,
    mut score: impl FnMut(u64) -> Result<f32, E>,
) -> Result<(u64, u64), E> {
    let mut first = Choice::none(frames.start);
    let mut seen = Vec::new();
    for frame in frames.clone() {
        let score = score(frame)?;
        seen.push((frame, score));
        first.see_first(frame, score);
        if first.score + TIE >= 1.0 {
            break;
        }
    }
    let mut tail = Vec::new();
    let unseen = frames.start.saturating_add(seen.len() as u64)..frames.end;
    for frame in unseen.rev() {
        let score = score(frame)?;
        tail.push((frame, score));
        if score >= 1.0 - TIE {
            // Nothing before this frame can change what comes after it.
            seen.clear();
            break;
        }
    }
    let mut last = Choice::none(frames.end.saturating_sub(1));
    for (frame, score) in seen.into_iter().chain(tail.into_iter().rev()) {
        last.see_last(frame, score);
    }
    Ok((first.frame, last.frame))
}

struct Choice {
    frame: u64,
    score: f32,
}

impl Choice {
    const fn none(frame: u64) -> Self {
        Self { frame, score: -1.0 }
    }

    /// Keep the earlier frame of a tie.
    fn see_first(&mut self, frame: u64, score: f32) {
        if score > self.score + TIE {
            *self = Self { frame, score };
        }
    }

    /// Keep the later frame of a tie.
    fn see_last(&mut self, frame: u64, score: f32) {
        if score >= self.score - TIE {
            *self = Self { frame, score };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The rule as it was written, over every frame.
    fn full_scan(frames: Range<u64>, scores: &[f32]) -> (u64, u64) {
        let mut first = (frames.start, -1.0_f32);
        let mut last = (frames.end.saturating_sub(1), -1.0_f32);
        for (frame, &score) in frames.zip(scores) {
            if score > first.1 + 1e-4 {
                first = (frame, score);
            }
            if score >= last.1 - 1e-4 {
                last = (frame, score);
            }
        }
        (first.0, last.0)
    }

    fn chosen(scores: &[f32]) -> ((u64, u64), usize) {
        let start = 7;
        let mut looked_at = std::collections::BTreeSet::new();
        let found = most_visible(start..start + scores.len() as u64, |frame| {
            assert!(looked_at.insert(frame), "frame {frame} is looked at once");
            Ok::<_, ()>(scores[usize::try_from(frame - start).unwrap()])
        })
        .unwrap();
        (found, looked_at.len())
    }

    /// Every cue of up to six frames whose scores lie on and around the ties,
    /// full and partial, and a not-a-number among them.
    #[test]
    fn the_early_stop_chooses_the_frames_of_the_full_scan() {
        let full = 1.0_f32;
        let below = |score: f32| f32::from_bits(score.to_bits() - 1);
        let values = [
            0.0,
            0.5,
            0.5 + 1e-4,
            full,
            below(full),
            full - 1e-4,
            below(full - 1e-4),
            full - 2e-4,
            f32::NAN,
        ];
        let mut cues = 0;
        for length in 0..=6_u32 {
            for mut pick in 0..values.len().pow(length) {
                let scores: Vec<_> = (0..length)
                    .map(|_| {
                        let score = values[pick % values.len()];
                        pick /= values.len();
                        score
                    })
                    .collect();
                let frames = 7..7 + u64::from(length);
                assert_eq!(chosen(&scores).0, full_scan(frames, &scores), "{scores:?}");
                cues += 1;
            }
        }
        println!("REVIEW_PROBES {cues} cues agree");
    }

    /// A slow fade moves the last choice down in steps smaller than a tie.
    #[test]
    fn a_slow_fade_out_chooses_the_frames_of_the_full_scan() {
        let fade: Vec<f32> = (0..5_000_u16)
            .map(|frame| 1.0 - f32::from(frame) * 5e-5)
            .collect();
        for from in [0, 1, 3, 4_000] {
            let scores = &fade[from..];
            let frames = 7..7 + scores.len() as u64;
            assert_eq!(chosen(scores).0, full_scan(frames, scores));
        }
    }

    #[test]
    fn a_long_cue_is_looked_at_only_at_its_ends() {
        let mut scores = vec![1.0_f32; 100_000];
        for (index, score) in [0.0, 0.5].into_iter().enumerate() {
            scores[index] = score;
            scores[99_999 - index] = score;
        }
        let (found, looked_at) = chosen(&scores);
        assert_eq!(found, (7 + 2, 7 + 99_997));
        assert_eq!(looked_at, 6);
    }
}
