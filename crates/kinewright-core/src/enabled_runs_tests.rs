use std::cell::Cell;

use super::*;
use crate::{CURVE_SCALE, Clip, ClipContent, ClipId, ease_kernel};

thread_local! {
    /// How many frames were looked at.
    pub(crate) static LOOKS: Cell<u64> = const { Cell::new(0) };
}

/// The runs as they were found before: one frame after the other.
fn frame_by_frame(clip: &Clip, start: i64, end: i64) -> Vec<(TimeCode, TimeCode)> {
    let mut runs = Vec::new();
    let mut cursor = start;
    while cursor < end {
        if !clip.is_enabled_at(TimeCode(cursor)) {
            cursor += 1;
            continue;
        }
        let run_start = cursor;
        cursor += 1;
        while cursor < end && clip.is_enabled_at(TimeCode(cursor)) {
            cursor += 1;
        }
        runs.push((TimeCode(run_start), TimeCode(cursor)));
    }
    runs
}

fn switched(keys: &[(i64, i64, KeyframeInterpolation)]) -> Clip {
    let keyframes = keys
        .iter()
        .map(|&(at, value, interpolation)| Keyframe {
            at: TimeCode(at),
            value,
            interpolation,
            tangent_in: 0,
            tangent_out: 0,
        })
        .collect();
    let span = TimeCode::ZERO..TimeCode(1);
    let mut clip = Clip::showing(ClipId(1), ClipContent::Adjustment, span, TimeCode::ZERO);
    // The curve decides, not the switch below it.
    clip.enabled = false;
    clip.enabled_curve = Some(Box::new(AutomationCurve {
        motion: None,
        keyframes,
    }));
    clip
}

#[track_caller]
fn assert_same(clip: &Clip, start: i64, end: i64) {
    assert_eq!(
        clip.enabled_runs(TimeCode(start), TimeCode(end)),
        frame_by_frame(clip, start, end),
        "{start}..{end} of {:?}",
        clip.enabled_curve
    );
}

const EASES: [KeyframeInterpolation; 9] = [
    KeyframeInterpolation::Hold,
    KeyframeInterpolation::Linear,
    KeyframeInterpolation::EaseIn,
    KeyframeInterpolation::EaseOut,
    KeyframeInterpolation::EaseInOut,
    bezier(255, 0, 0, 255),
    bezier(0, 255, 255, 0),
    bezier(0, 0, 0, 255),
    bezier(64, 255, 190, 255),
];

const fn bezier(x1: u8, y1: u8, x2: u8, y2: u8) -> KeyframeInterpolation {
    KeyframeInterpolation::Bezier { x1, y1, x2, y2 }
}

/// A fixed sequence of numbers, so that a failure repeats.
struct Numbers(u64);

impl Numbers {
    fn upto(&mut self, limit: usize) -> usize {
        self.0 = (self.0)
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        usize::try_from(self.0 >> 33).unwrap() % limit
    }

    fn within(&mut self, range: std::ops::Range<i64>) -> i64 {
        let length = usize::try_from(range.end - range.start).unwrap();
        range.start + i64::try_from(self.upto(length)).unwrap()
    }
}

/// Curves of up to six keys, some before or after the range, and ranges that
/// start or end anywhere, also between two keys. One in four has values a
/// project cannot hold, which may pass 1 and come back.
#[test]
fn the_runs_are_those_of_a_walk_over_every_frame() {
    let mut numbers = Numbers(7);
    let mut flips = 0;
    for round in 0..6_000 {
        let mut at = numbers.within(-40..60);
        let keys: Vec<_> = (0..numbers.within(1..7))
            .map(|_| {
                let value = if round % 4 == 0 {
                    [-900_000, -1, 0, 1, 2, 3, 900_000, i64::MAX][numbers.upto(8)]
                } else {
                    numbers.within(0..2)
                };
                let key = (at, value, EASES[numbers.upto(EASES.len())]);
                at += numbers.within(1..40);
                key
            })
            .collect();
        let clip = switched(&keys);
        let start = numbers.within(-50..120);
        let end = start + numbers.within(-1..150);
        assert_same(&clip, start, end);
        // One frame on its own.
        assert_same(&clip, start, start + 1);
        flips += clip.enabled_runs(TimeCode(start), TimeCode(end)).len();
    }
    assert!(flips > 3_000, "most of them are on for a while: {flips}");
}

#[test]
fn the_edges_of_a_curve_are_exact() {
    let hold = KeyframeInterpolation::Hold;
    let linear = KeyframeInterpolation::Linear;
    for keys in [
        vec![],
        vec![(10, 1, linear)],
        vec![(10, 0, linear)],
        // On at one frame alone, by keys and by rounding.
        vec![(0, 0, hold), (20, 1, hold), (21, 0, hold)],
        vec![(0, 0, linear), (1, 1, linear), (2, 0, linear)],
        // Runs that meet are one.
        vec![(0, 1, hold), (5, 1, linear), (9, 1, hold), (12, 0, hold)],
        // Keys no project can hold: in no order, and further apart than fits.
        vec![(20, 1, linear), (10, 0, linear), (30, 1, hold)],
        vec![(10, 0, linear), (10, 1, linear)],
        vec![(i64::MIN, 1, linear), (i64::MAX, 0, linear)],
    ] {
        let clip = switched(&keys);
        for (start, end) in [(0, 40), (-5, 12), (10, 11), (20, 21), (9, 9), (12, 3)] {
            assert_same(&clip, start, end);
        }
    }
}

/// Long ramps give many frames the same progress, where rounding shows most.
#[test]
fn a_long_ramp_flips_at_the_same_frame() {
    for ease in &EASES[1..5] {
        for span in [1_223, 999_999, 2_500_001] {
            for (from, to) in [(0, 1), (1, 0)] {
                let clip = switched(&[(0, from, *ease), (span, to, *ease)]);
                assert_same(&clip, -3, span + 3);
            }
        }
    }
}

/// What the search relies on: once an ease has reached the half at which a
/// switch flips, it stays there.
#[test]
fn an_ease_passes_the_half_once() {
    let half = CURVE_SCALE / 2;
    for ease in &EASES[1..5] {
        let first = (0..=CURVE_SCALE).find(|at| ease_kernel(*at, *ease) >= half);
        let after = first.unwrap()..=CURVE_SCALE;
        assert!(after.into_iter().all(|at| ease_kernel(at, *ease) >= half));
    }
    for corner in 0..625 {
        let side = |place: u32| [0, 1, 100, 254, 255][corner / 5_usize.pow(place) % 5];
        let ease = bezier(side(0), side(1), side(2), side(3));
        let steps = (0..=CURVE_SCALE).step_by(20_011);
        let eased: Vec<_> = steps.map(|at| ease_kernel(at, ease)).collect();
        assert!(eased.is_sorted(), "{ease:?}");
    }
}

/// A colour can be this long. A walk looks at every frame of it.
#[test]
fn a_ramp_over_a_hundred_million_frames_takes_a_few_looks() {
    const LONG: i64 = 100_000_000;
    let ramp = KeyframeInterpolation::EaseInOut;
    let clip = switched(&[(0, 0, ramp), (LONG, 1, ramp)]);
    LOOKS.set(0);
    let runs = clip.enabled_runs(TimeCode::ZERO, TimeCode(LONG));
    assert_eq!(runs, [(TimeCode(LONG / 2), TimeCode(LONG))]);
    assert!(LOOKS.get() <= 27, "{}", LOOKS.get());
}
