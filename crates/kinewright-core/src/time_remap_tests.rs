use super::*;
use crate::{AssetId, ClipContent, ClipId};

/// A fixed-seed generator, so a failure repeats.
struct Random(u64);
impl Random {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn range(&mut self, range: Range<i64>) -> i64 {
        let span = u64::try_from(range.end - range.start).unwrap();
        range.start + i64::try_from(self.next() % span).unwrap()
    }
    fn byte(&mut self) -> u8 {
        u8::try_from(self.next() % 256).unwrap()
    }
    fn easing(&mut self) -> KeyframeInterpolation {
        match self.next() % 7 {
            0 => KeyframeInterpolation::Hold,
            1 | 2 => KeyframeInterpolation::Linear,
            3 => KeyframeInterpolation::EaseIn,
            4 => KeyframeInterpolation::EaseOut,
            5 => KeyframeInterpolation::EaseInOut,
            _ => KeyframeInterpolation::Bezier {
                x1: EVEN_TIME.0,
                y1: self.byte(),
                x2: EVEN_TIME.1,
                y2: self.byte(),
            },
        }
    }
    fn curve(&mut self, points: usize) -> AutomationCurve {
        let mut at = self.range(-40..20);
        let keyframes = (0..points)
            .map(|_| {
                let made = key(at, self.range(0..500_000), self.easing());
                at += self.range(1..40);
                made
            })
            .collect();
        AutomationCurve {
            keyframes,
            motion: None,
        }
    }
    fn remap(&mut self) -> TimeRemap {
        let points = usize::try_from(self.range(1..9)).unwrap();
        TimeRemap {
            fractions: None,
            curve: self.curve(points),
            duration: TimeCode(self.range(1..200)),
            sampling: FrameSampling::Nearest,
        }
    }
    /// A curve whose timing curves have both handles anywhere.
    fn hand_drawn(&mut self) -> TimeRemap {
        let mut remap = self.remap();
        for key in &mut remap.curve.keyframes {
            if matches!(key.interpolation, KeyframeInterpolation::Bezier { .. }) {
                key.interpolation = KeyframeInterpolation::Bezier {
                    x1: self.byte(),
                    y1: self.byte(),
                    x2: self.byte(),
                    y2: self.byte(),
                };
            }
        }
        remap
    }
}

fn key(at: i64, value: i64, interpolation: KeyframeInterpolation) -> Keyframe {
    Keyframe {
        at: TimeCode(at),
        value,
        interpolation,
        tangent_in: 0,
        tangent_out: 0,
    }
}

/// The curve worked out the long way: a walk over every point, and each easing
/// as a cubic in Bernstein form with thirds and 255ths as whole numbers.
fn slow_position(keys: &[Keyframe], at: i64) -> i64 {
    if at < keys[0].at.0 {
        return keys[0].value;
    }
    for pair in keys.windows(2) {
        if at < pair[0].at.0 || at >= pair[1].at.0 {
            continue;
        }
        let whole = i128::from(pair[1].at.0 - pair[0].at.0);
        let t = i128::from(at - pair[0].at.0);
        let u = whole - t;
        // Progress at the two handles, in thirds of 255.
        let (one, two) = match pair[0].interpolation {
            KeyframeInterpolation::Hold => return pair[0].value,
            KeyframeInterpolation::Linear => (255, 510),
            KeyframeInterpolation::EaseIn => (0, 255),
            KeyframeInterpolation::EaseOut => (510, 765),
            KeyframeInterpolation::EaseInOut => (0, 765),
            KeyframeInterpolation::Bezier { y1, y2, .. } => {
                (3 * i128::from(y1), 3 * i128::from(y2))
            }
        };
        let (from, to) = (i128::from(pair[0].value), i128::from(pair[1].value));
        let scale = 765 * whole * whole * whole;
        let progress = 3 * u * u * t * one + 3 * u * t * t * two + 765 * t * t * t;
        let sum = from * (scale - progress) + to * progress;
        return i64::try_from(sum.div_euclid(scale)).unwrap();
    }
    keys[keys.len() - 1].value
}

fn clip(remap: Option<TimeRemap>, speed_percent: u32, source_range: Range<TimeCode>) -> Clip {
    Clip {
        asset: AssetId(1),
        speed_percent,
        time_remap: remap.map(Box::new),
        ..Clip::showing(ClipId(1), ClipContent::Media, source_range, TimeCode::ZERO)
    }
}

#[test]
fn every_position_matches_the_curve_worked_out_the_long_way() {
    let mut random = Random(0x9E37_79B9_7F4A_7C15);
    for _ in 0..4_000 {
        let remap = random.remap();
        for at in -50..remap.duration.0 + 50 {
            assert_eq!(
                source_position(&remap.curve.keyframes, at),
                slow_position(&remap.curve.keyframes, at),
                "frame {at} of {remap:?}"
            );
        }
    }
}

#[test]
fn a_position_never_leaves_the_span_of_its_two_points() {
    let mut random = Random(77);
    for _ in 0..4_000 {
        let remap = random.hand_drawn();
        for pair in remap.curve.keyframes.windows(2) {
            let (low, high) = (
                pair[0].value.min(pair[1].value),
                pair[0].value.max(pair[1].value),
            );
            for at in pair[0].at.0..=pair[1].at.0 {
                assert!((low..=high).contains(&remap.position(TimeCode(at))));
            }
        }
    }
}

/// The cubic's height after `elapsed` of its time, from its definition: find
/// the parameter by halving, in floating point.
fn drawn_height([x1, y1, x2, y2]: [u8; 4], elapsed: f64) -> f64 {
    let along = |t: f64, one: u8, two: u8| {
        let (one, two) = (f64::from(one) / 255.0, f64::from(two) / 255.0);
        3.0 * (1.0 - t).powi(2) * t * one + 3.0 * (1.0 - t) * t * t * two + t.powi(3)
    };
    // Where the handles make an end upright, halving cannot get near it.
    if elapsed <= 0.0 || elapsed >= 1.0 {
        return elapsed.clamp(0.0, 1.0);
    }
    let (mut low, mut high) = (0.0, 1.0);
    for _ in 0..80 {
        let middle = f64::midpoint(low, high);
        if along(middle, x1, x2) < elapsed {
            low = middle;
        } else {
            high = middle;
        }
    }
    along(high, y1, y2)
}

#[test]
fn a_hand_drawn_timing_curve_is_the_cubic_through_its_handles() {
    let mut random = Random(0x5DEE_CE66);
    let travel = 1_000_000_000_i64;
    for round in 0..3_000 {
        // The corners too, where the curve starts or ends upright.
        let mut byte = || match random.range(0..4) {
            0 => 0,
            1 => 255,
            _ => random.byte(),
        };
        let handles = [byte(), byte(), byte(), byte()];
        let [x1, y1, x2, y2] = handles;
        let shape = KeyframeInterpolation::Bezier { x1, y1, x2, y2 };
        let span = random.range(1..400);
        let falls = round % 2 == 1;
        let (from, to) = if falls { (travel, 0) } else { (0, travel) };
        let keys = [key(0, from, shape), key(span, to, shape)];
        for at in 0..=span {
            let place = source_position(&keys, at);
            let gone = if falls { travel - place } else { place };
            let part = |value: i64| f64::from(i32::try_from(value).unwrap());
            let (gone, elapsed) = (part(gone) / part(1_000_000_000), part(at) / part(span));
            // Its time and its height each have steps of a millionth.
            let step = 1.0e-6;
            let least = drawn_height(handles, (elapsed - step).max(0.0)) - 2.0 * step;
            let most = drawn_height(handles, (elapsed + step).min(1.0)) + 2.0 * step;
            assert!(
                (least..=most).contains(&gone),
                "{gone} is not in {least}..={most} at {at} of {span} in {shape:?}"
            );
        }
    }
}

#[test]
fn a_straight_line_shows_what_a_constant_speed_does() {
    let rates = [
        (24, 1),
        (25, 1),
        (30, 1),
        (60, 1),
        (30_000, 1001),
        (24_000, 1001),
    ]
    .map(|(n, d)| Rational::new(n, d).unwrap());
    let mut random = Random(5);
    let mut whole = 0;
    for _ in 0..3_000 {
        let source_fps = rates[usize::try_from(random.range(0..6)).unwrap()];
        let project = rates[usize::try_from(random.range(0..6)).unwrap()];
        let speed = u32::try_from(random.range(10..1_000)).unwrap();
        let range = TimeCode(random.range(0..500))..TimeCode(100_000);
        let constant = clip(None, speed, range.clone());
        // One whole cycle of the ratio is an exact number of source frames.
        let rate = crate::speed_scaled_fps(source_fps, speed).unwrap();
        let up = i128::from(rate.numerator()) * i128::from(project.denominator());
        let down = i128::from(rate.denominator()) * i128::from(project.numerator());
        let (mut a, mut b) = (up, down);
        while b != 0 {
            (a, b) = (b, a % b);
        }
        let (up, down) = (
            i64::try_from(up / a).unwrap(),
            i64::try_from(down / a).unwrap(),
        );
        if down > 10_000 {
            continue;
        }
        whole += 1;
        let start = range.start.0 * MILLI_FRAMES;
        let line = TimeRemap {
            fractions: None,
            curve: AutomationCurve {
                keyframes: vec![
                    key(0, start, KeyframeInterpolation::Linear),
                    key(
                        down,
                        start + up * MILLI_FRAMES,
                        KeyframeInterpolation::Linear,
                    ),
                ],
                motion: None,
            },
            duration: TimeCode(down),
            sampling: FrameSampling::Nearest,
        };
        let ramped = clip(Some(line), 100, range.clone());
        for at in (0..=down.min(300)).map(TimeCode) {
            let show = |clip: &Clip| {
                clip_time_map(source_fps, clip)
                    .unwrap()
                    .moment(&range, at, project)
                    .unwrap()
            };
            assert_eq!(show(&ramped), show(&constant), "{speed}% at {at}");
        }
    }
    assert!(whole > 500, "only {whole} exact ratios were compared");
}

#[test]
fn the_source_range_is_the_frames_shown() {
    let mut random = Random(11);
    for _ in 0..4_000 {
        let remap = random.remap();
        let shown: Vec<_> = (0..remap.duration.0)
            .map(|at| slow_position(&remap.curve.keyframes, at).div_euclid(MILLI_FRAMES))
            .collect();
        let (low, high) = (*shown.iter().min().unwrap(), *shown.iter().max().unwrap());
        assert_eq!(
            remap.source_range(None),
            Ok(TimeCode(low)..TimeCode(high + 1)),
            "{remap:?}"
        );
        // Only the clip's last frame may lie one past the end of the source.
        let (last, before) = shown.split_last().unwrap();
        let rounds = *last == high && high > low && before.iter().all(|frame| *frame < high);
        assert_eq!(
            remap.source_range(Some(TimeCode(high))).ok(),
            rounds.then_some(TimeCode(low)..TimeCode(high)),
            "{remap:?}"
        );
        assert!(remap.source_range(Some(TimeCode(high - 1))).is_err());
        // Blending needs the frame after the last too, where it mixes it in.
        let blend = TimeRemap {
            sampling: FrameSampling::Blend,
            ..remap
        };
        let mixes = (0..blend.duration.0)
            .map(|at| slow_position(&blend.curve.keyframes, at))
            .any(|place| place > high * MILLI_FRAMES);
        assert_eq!(
            blend.source_range(None),
            Ok(TimeCode(low)..TimeCode(high + 1 + i64::from(mixes)))
        );
    }
}

fn check_visible_extremes(remap: &TimeRemap) {
    remap.check().unwrap();
    // Include the shorter prefix used to check final-frame rounding.
    let last = remap.duration.0 - 1;
    for end in [0, (last - 1).max(0), last] {
        let positions = (0..=end).map(|i| remap.position(TimeCode(i)));
        let min = positions.clone().min().unwrap();
        let max = positions.max().unwrap();
        assert_eq!(remap.places_reached(end), (min, max), "end frame {end}");
    }
}

#[test]
fn cut_curves_reach_the_same_extremes_as_sampling_every_frame() {
    let mut random = Random(431);
    for divisor in [3, u64::MAX] {
        for _ in 0..512 {
            let mut remap = random.hand_drawn();
            for key in &mut remap.curve.keyframes {
                key.value -= 250_000;
            }
            check_visible_extremes(&remap);
            let count = remap.curve.keyframes.len();
            remap.fractions = Some(Box::new(TimeRemapFractions {
                divisor,
                remainders: (0..count).map(|_| random.next() % divisor).collect(),
            }));
            check_visible_extremes(&remap);
        }
    }
}

#[test]
fn cutting_a_full_curve_keeps_only_visible_extremes_in_both_directions() {
    let mut random = Random(165);
    let bezier = KeyframeInterpolation::Bezier {
        x1: 233,
        y1: 26,
        x2: 19,
        y2: 245,
    };
    let count = i64::try_from(TIME_REMAP_KEYS_MAX).unwrap();
    for step in [1, 7] {
        let curve = TimeRemap {
            duration: TimeCode((count - 1) * step + 1),
            sampling: FrameSampling::Blend,
            curve: AutomationCurve {
                keyframes: (0..count)
                    .map(|i| key(i * step, random.range(0..500_000), bezier))
                    .collect(),
                motion: None,
            },
            fractions: None,
        };
        check_visible_extremes(&curve);
        let cut = curve.trimmed(TimeCode(count / 2 * step + 2), TimeCode(32));
        check_visible_extremes(&cut);
        check_visible_extremes(&cut.mirrored().unwrap());
    }
}

#[test]
fn every_run_that_shows_a_source_frame_is_found() {
    let mut random = Random(23);
    for _ in 0..4_000 {
        let remap = random.remap();
        let reached = (0..remap.duration.0)
            .map(|local| frame_of(slow_position(&remap.curve.keyframes, local)))
            .collect::<Vec<_>>();
        let low = *reached.iter().min().unwrap();
        let source = TimeCode(low)..TimeCode(reached.iter().max().unwrap() + 1);
        let start = random.range(low - 3..source.end.0 + 3);
        let wanted = TimeCode(start)..TimeCode(start + random.range(1..6));
        let map = ClipTimeMap::Remap(&remap);
        let runs = map.showing(&source, &wanted, Rational::default()).unwrap();
        assert!(
            runs.windows(2).all(|pair| pair[0].end < pair[1].start),
            "{runs:?}"
        );
        for (local, frame) in (0..).zip(&reached) {
            assert_eq!(
                runs.iter().any(|run| run.contains(&TimeCode(local))),
                wanted.contains(&TimeCode(*frame)),
                "{wanted:?} at {local} in {remap:?}"
            );
        }
    }
}

#[test]
fn a_mirrored_curve_shows_every_frame_in_the_opposite_order() {
    let mut random = Random(29);
    for _ in 0..8_000 {
        let remap = random.hand_drawn();
        let mirrored = remap.mirrored().unwrap();
        let last = remap.duration.0 - 1;
        for at in 0..=last {
            assert_eq!(
                mirrored.position(TimeCode(last - at)),
                remap.position(TimeCode(at)),
                "{at} in {remap:?}"
            );
        }
    }
}

#[test]
fn a_curve_too_large_to_turn_round_is_refused() {
    let curve = |keyframes| TimeRemap {
        fractions: None,
        curve: AutomationCurve {
            keyframes,
            motion: None,
        },
        duration: TimeCode(10),
        sampling: FrameSampling::Nearest,
    };
    // Held stretches take a point each to hold the other end's frame.
    let held = (0..4_096).map(|at| key(at * 3, at, KeyframeInterpolation::Hold));
    let held = curve(held.collect());
    assert_eq!(held.check(), Ok(()));
    let reason = held.mirrored().unwrap_err();
    assert!(reason.contains("more than 4096 points"), "{reason}");
    // A point as far before the clip as it may be would land too far after it.
    let far = curve(vec![
        key(-TIME_REMAP_FRAMES_MAX, 0, KeyframeInterpolation::Linear),
        key(9, 9_000, KeyframeInterpolation::Linear),
    ]);
    assert_eq!(far.check(), Ok(()));
    let reason = far.mirrored().unwrap_err();
    assert!(reason.contains("too far from the clip"), "{reason}");
}

/// Holding there for many frames is not the rounding of one.
#[test]
fn a_curve_may_not_stay_past_the_end_of_its_source() {
    let straight = KeyframeInterpolation::Linear;
    let mut remap = TimeRemap {
        fractions: None,
        curve: AutomationCurve {
            keyframes: vec![
                key(0, 0, straight),
                key(10, 100_999, straight),
                key(60, 100_999, straight),
            ],
            motion: None,
        },
        duration: TimeCode(61),
        sampling: FrameSampling::Nearest,
    };
    let end = Some(TimeCode(100));
    assert!(remap.source_range(end).is_err());
    remap.duration = TimeCode(11);
    assert_eq!(remap.source_range(end), Ok(TimeCode(0)..TimeCode(100)));
}

#[test]
fn blending_mixes_the_next_frame_except_at_the_last() {
    let mut remap = TimeRemap {
        fractions: None,
        curve: AutomationCurve {
            keyframes: vec![
                key(0, 0, KeyframeInterpolation::Linear),
                key(40, 10_000, KeyframeInterpolation::Linear),
            ],
            motion: None,
        },
        duration: TimeCode(40),
        sampling: FrameSampling::Blend,
    };
    let range = remap.source_range(Some(TimeCode(10))).unwrap();
    let show = |remap: &TimeRemap, at| {
        let it = remap.moment(&range, TimeCode(at));
        (it.frame.0, it.next)
    };
    assert_eq!(
        (0..5).map(|at| show(&remap, at)).collect::<Vec<_>>(),
        [(0, 0), (0, 250), (0, 500), (0, 750), (1, 0)]
    );
    assert_eq!(show(&remap, 39), (9, 0), "there is no frame after the last");
    remap.sampling = FrameSampling::Nearest;
    assert_eq!(show(&remap, 3), (0, 0));
}

#[test]
fn curves_that_cannot_play_are_refused() {
    let good = Random(3).remap();
    assert_eq!(good.check(), Ok(()));
    let bad = |change: &dyn Fn(&mut TimeRemap)| {
        let mut remap = good.clone();
        change(&mut remap);
        assert!(remap.check().is_err(), "{remap:?}");
    };
    bad(&|remap| remap.curve.keyframes.clear());
    bad(&|remap| remap.duration = TimeCode(0));
    bad(&|remap| remap.duration = TimeCode(TIME_REMAP_FRAMES_MAX + 1));
    bad(&|remap| remap.curve.keyframes[0].at = TimeCode(i64::MIN));
    bad(&|remap| remap.curve.keyframes[0].value = i64::MIN);
    bad(&|remap| {
        let first = remap.curve.keyframes[0];
        remap.curve.keyframes.insert(0, first);
    });
    bad(&|remap| {
        remap.curve.keyframes = (0..=4_096)
            .map(|at| key(at, 0, KeyframeInterpolation::Linear))
            .collect();
    });
}

#[test]
fn the_largest_curve_allowed_does_not_overflow() {
    let bezier = |x1, y1, x2, y2| KeyframeInterpolation::Bezier { x1, y1, x2, y2 };
    let (first, second) = EVEN_TIME;
    let far = TIME_REMAP_POSITION_MAX;
    for interpolation in [
        KeyframeInterpolation::Hold,
        KeyframeInterpolation::Linear,
        KeyframeInterpolation::EaseIn,
        KeyframeInterpolation::EaseOut,
        KeyframeInterpolation::EaseInOut,
        bezier(first, 255, second, 255),
        bezier(first, 255, second, 0),
        bezier(0, 255, 0, 255),
        bezier(255, 0, 255, 0),
    ] {
        for (from, to) in [(0, far), (far, 0), (-far, far), (far, -far), (-far, -far)] {
            let remap = TimeRemap {
                fractions: None,
                curve: AutomationCurve {
                    keyframes: vec![
                        key(-TIME_REMAP_FRAMES_MAX, from, interpolation),
                        key(TIME_REMAP_FRAMES_MAX, to, interpolation),
                    ],
                    motion: None,
                },
                duration: TimeCode(TIME_REMAP_FRAMES_MAX),
                sampling: FrameSampling::Blend,
            };
            assert_eq!(remap.check(), Ok(()));
            let even = !matches!(interpolation, KeyframeInterpolation::Bezier { x1, x2, .. }
                if (x1, x2) != EVEN_TIME);
            for at in [-TIME_REMAP_FRAMES_MAX + 1, 0, TIME_REMAP_FRAMES_MAX - 1] {
                let place = remap.position(TimeCode(at));
                assert!((from.min(to)..=from.max(to)).contains(&place));
                if even {
                    assert_eq!(place, slow_position(&remap.curve.keyframes, at));
                }
            }
            // None of these may overflow, whatever they answer.
            let range = remap.source_range(None);
            let ends = [0, TIME_REMAP_FRAMES_MAX - 1].map(|at| remap.position(TimeCode(at)));
            assert_eq!(range.is_ok(), ends[0].min(ends[1]) >= 0);
            let _ = remap.source_range(Some(TimeCode(i64::MAX)));
            let _ = remap.spare(Some(TimeCode(1_000)), true, i64::MAX);
            let _ = remap.spare(None, false, i64::MAX);
            let _ = remap.trimmed(TimeCode(i64::MIN), TimeCode(i64::MAX));
            assert!(remap.mirrored().is_err(), "a point lands too far away");
            let source = TimeCode(0)..TimeCode(far / MILLI_FRAMES);
            let map = ClipTimeMap::Remap(&remap);
            let wanted = TimeCode(5)..TimeCode(9);
            map.showing(&source, &wanted, Rational::default()).unwrap();
        }
    }
}

fn fractional_line() -> TimeRemap {
    let straight = KeyframeInterpolation::Linear;
    TimeRemap {
        duration: TimeCode(7),
        sampling: FrameSampling::Nearest,
        curve: AutomationCurve {
            keyframes: vec![key(0, 999, straight), key(6, 1000, straight)],
            motion: None,
        },
        fractions: Some(Box::new(TimeRemapFractions {
            divisor: 3,
            remainders: vec![2, 2],
        })),
    }
}

#[test]
fn a_fractional_line_reaches_the_next_picture_on_the_exact_frame() {
    let line = fractional_line();
    let source = TimeCode(0)..TimeCode(2);
    assert_eq!(line.source_range(None).unwrap(), source);
    let wanted = TimeCode(1)..TimeCode(2);
    assert_eq!(
        line.showing(&source, &wanted),
        vec![TimeCode(2)..TimeCode(7)]
    );
    let reverse = line.mirrored().unwrap();
    assert_eq!(
        reverse.showing(&source, &wanted),
        vec![TimeCode(0)..TimeCode(5)]
    );
    assert_eq!(reverse.mirrored().unwrap(), line);
    let mut plain = line;
    plain.fractions = None;
    let file = serde_json::to_value(&plain).unwrap();
    assert!(file.get("fractions").is_none());
    assert_eq!(serde_json::from_value::<TimeRemap>(file).unwrap(), plain);
}

#[test]
fn each_fraction_belongs_to_one_speed_point() {
    for (divisor, remainders) in [
        (0, vec![0, 0]),
        (3, vec![1]),
        (3, vec![1, 2, 0]),
        (3, vec![3, 0]),
    ] {
        let mut line = fractional_line();
        line.fractions = Some(Box::new(TimeRemapFractions {
            divisor,
            remainders,
        }));
        assert!(line.source_range(None).is_err());
    }
}

#[test]
fn a_fractional_line_at_both_limits_stays_within_its_endpoints() {
    let mut line = fractional_line();
    let span = TIME_REMAP_FRAMES_MAX;
    let far = TIME_REMAP_POSITION_MAX;
    let straight = KeyframeInterpolation::Linear;
    line.curve.keyframes = vec![key(-span, -far, straight), key(span, far, straight)];
    let parts = line.fractions.as_mut().unwrap();
    parts.divisor = u64::MAX;
    parts.remainders = vec![u64::MAX - 1, 1];
    let reversed = line.mirrored();
    assert!(
        reversed.is_err(),
        "the reflected point would be outside the time limit"
    );
    line.check().unwrap();
    for at in [-span, -1, 0, 1, span] {
        assert_eq!(line.position(TimeCode(at)), at * (far / span));
    }
}

#[test]
fn fractions_reach_the_same_picture_on_an_eased_segment_in_both_directions() {
    let mut line = fractional_line();
    for (kind, first_visible) in [
        (KeyframeInterpolation::Hold, 6),
        (KeyframeInterpolation::Linear, 2),
        (KeyframeInterpolation::EaseIn, 4),
        (KeyframeInterpolation::EaseOut, 2),
        (KeyframeInterpolation::EaseInOut, 3),
    ] {
        line.curve.keyframes[0].interpolation = kind;
        line.check().unwrap();
        let reverse = line.mirrored().unwrap();
        for frame in 0..7 {
            let expected = if frame < first_visible { 999 } else { 1000 };
            assert_eq!(
                line.position(TimeCode(frame)),
                expected,
                "{kind:?}, {frame}"
            );
            assert_eq!(
                reverse.position(TimeCode(6 - frame)),
                expected,
                "{kind:?}, {frame}"
            );
        }
    }
}

#[test]
fn fractions_retain_the_last_unit_on_a_long_cubic() {
    let mut line = fractional_line();
    let far = TIME_REMAP_FRAMES_MAX;
    let cubic = KeyframeInterpolation::Bezier {
        x1: 85,
        y1: 0,
        x2: 170,
        y2: 255,
    };
    line.curve.keyframes = vec![
        key(-far, 999, cubic),
        key(far, 1000, KeyframeInterpolation::Linear),
    ];
    let parts = line.fractions.as_mut().unwrap();
    parts.divisor = u64::MAX;
    parts.remainders = vec![u64::MAX / 2, u64::MAX / 2 + 1];
    line.check().unwrap();
    // Smoothstep is exactly one half at the centre.
    assert_eq!(line.position(TimeCode(-1)), 999);
    assert_eq!(line.position(TimeCode(0)), 1000);
    assert_eq!(line.position(TimeCode(1)), 1000);
    line.fractions.as_mut().unwrap().remainders[1] -= 1;
    assert_eq!(line.position(TimeCode(0)), 999);
}

#[test]
fn reverse_audio_turns_between_picture_boundaries() {
    let linear = KeyframeInterpolation::Linear;
    let remap = TimeRemap {
        curve: AutomationCurve {
            keyframes: vec![
                key(0, 30_000, linear),
                key(30, 0, linear),
                key(60, 30_000, linear),
            ],
            motion: None,
        },
        duration: TimeCode(60),
        sampling: FrameSampling::Nearest,
        fractions: None,
    };
    assert_eq!(remap.audio_bounds(TimeCode(0), TimeCode(60)), (500, 30_000));
    assert_eq!(remap.audio_bounds(TimeCode(30), TimeCode(31)), (500, 1_000));
    assert_eq!(
        remap.audio_bounds(TimeCode(29), TimeCode(30)),
        (1_000, 2_000)
    );
}
