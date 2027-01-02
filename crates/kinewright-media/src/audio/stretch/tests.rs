use kinewright_core::{AutomationCurve, FrameSampling, Keyframe};

use super::*;
use crate::test_support::{pseudo_random_amplitude, rms, tone};

const RATE: u32 = 48_000;

fn constant(percent: u32, seconds: i64) -> TimeMap {
    let speed = f64::from(percent) / 100.0;
    TimeMap {
        speed: Speed::Constant(speed),
        source: RATE.into()..i64::from(RATE) * (1 + seconds),
        origin: 0,
        length: ((i64::from(RATE) * seconds) as f64 / speed) as i64,
        rate: RATE,
    }
}

fn curve(points: &[(i64, i64)], kind: KeyframeInterpolation) -> TimeMap {
    let duration = points.last().unwrap().0;
    let keyframes = (points.iter())
        .map(|&(at, to)| Keyframe {
            at: TimeCode(at),
            value: to * MILLI_FRAMES,
            interpolation: kind,
            tangent_in: 0,
            tangent_out: 0,
        })
        .collect();
    let places = points.iter().map(|point| point.1 * 1_600);
    TimeMap {
        speed: Speed::Curve {
            remap: Box::new(TimeRemap {
                curve: AutomationCurve {
                    keyframes,
                    motion: None,
                },
                fractions: None,
                duration: TimeCode(duration),
                sampling: FrameSampling::Nearest,
            }),
            project_frame: 1_600.0,
            source_frame: 1_600.0,
        },
        source: places.clone().min().unwrap()..places.max().unwrap(),
        origin: 0,
        length: duration * 1_600,
        rate: RATE,
    }
}

fn play(map: &TimeMap, range: Range<i64>, source: [&[f32]; 2]) -> Vec<f32> {
    let mut output = Vec::new();
    let mut at = range.start;
    let mut block: Option<Block> = None;
    while at < range.end {
        let grain = (at / map.hop()).min(map.hops() - 1);
        let index = (grain / BLOCK_HOPS).min(map.blocks() - 1);
        if block.as_ref().is_none_or(|block| block.index != index) {
            block = Some(
                Block::plan(map, index, 2, |wanted| {
                    Ok(wanted
                        .flat_map(|at| {
                            let inside = map.source.contains(&at);
                            source.map(|side| if inside { side[at as usize] } else { 1e6 })
                        })
                        .collect())
                })
                .unwrap(),
            );
        }
        let block = block.as_ref().unwrap();
        let chunk = block.render((grain - block.first) as usize, at, 2);
        at += chunk.len() as i64 / 2;
        output.extend(chunk);
    }
    output.truncate((range.end - range.start) as usize * 2);
    output
}

fn side(samples: &[f32], channel: usize) -> Vec<f32> {
    samples.iter().skip(channel).step_by(2).copied().collect()
}

fn level(samples: &[f32], frequency: f64) -> f64 {
    level_at_rate(samples, frequency, RATE)
}

fn level_at_rate(samples: &[f32], frequency: f64, rate: u32) -> f64 {
    let windows: Vec<_> = (samples.as_chunks::<8_192>().0.iter())
        .map(|window| amplitude(window, frequency, rate))
        .collect();
    assert!(!windows.is_empty());
    windows.iter().sum::<f64>() / windows.len() as f64
}

fn amplitude(samples: &[f32], frequency: f64, rate: u32) -> f64 {
    let (mut real, mut imaginary, mut weight) = (0.0, 0.0, 0.0);
    for (at, sample) in samples.iter().enumerate() {
        let (sin, cos) =
            (std::f64::consts::TAU * at as f64 * frequency / f64::from(rate)).sin_cos();
        let window = 0.5 - 0.5 * (std::f64::consts::TAU * at as f64 / samples.len() as f64).cos();
        real += f64::from(*sample) * window * cos;
        imaginary += f64::from(*sample) * window * sin;
        weight += window;
    }
    2.0 * real.hypot(imaginary) / weight
}

fn detuned(samples: &[f32], frequency: f64) -> f64 {
    let window = &samples[..samples.len().min(48_000)];
    let near = |cents: f64| amplitude(window, frequency * (cents / 1_200.0).exp2(), RATE);
    (-10..=10)
        .map(|step| f64::from(2 * step))
        .map(|cents| (near(cents), cents))
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .unwrap()
        .1
}

fn quietest(samples: &[f32]) -> f64 {
    (samples.as_chunks::<480>().0.iter())
        .map(|part| rms(part))
        .fold(f64::MAX, f64::min)
}

#[test]
fn tones_keep_their_pitch_level_and_side_at_every_constant_speed() {
    let long = 48_000 * 42;
    for (left, right) in [(440.0, 1_000.0), (97.3, 3_517.0), (6_000.0, 261.6)] {
        let source = [tone(left, 0.5, RATE, long), tone(right, 0.25, RATE, long)];
        for percent in [10, 50, 75, 99, 101, 125, 200, 400, 1_000] {
            let map = constant(percent, if percent > 200 { 40 } else { 4 });
            let span = (map.length / 2)..(map.length / 2 + 48_000).min(map.length);
            let heard = play(&map, span, [&source[0], &source[1]]);
            for (channel, own, other, amplitude) in [(0, left, right, 0.5), (1, right, left, 0.25)]
            {
                let heard = side(&heard, channel);
                let what = format!("{own} Hz at {percent}%");
                let kept = level(&heard, own);
                let kept = kept / amplitude;
                assert!((0.9..1.03).contains(&kept), "{what}: {kept}");
                let resampled = own * f64::from(percent) / 100.0;
                if (resampled - own).abs() > 20.0 {
                    let moved = level(&heard, resampled) / amplitude;
                    assert!(moved < 0.03, "{what}: {moved} at the resampled pitch");
                }
                let leak = level(&heard, other) / amplitude;
                assert!(leak < 0.03, "{what}: {leak} from the other side");
                let low = quietest(&heard) * f64::sqrt(2.0) / amplitude;
                assert!(low > 0.6, "{what}: a gap of {low}");
            }
        }
    }
}

#[test]
fn a_voice_keeps_its_harmonics() {
    let mut voice = vec![0.0; 48_000 * 6];
    for harmonic in 1..=24 {
        let part = tone(
            118.0 * f64::from(harmonic),
            0.2 / harmonic as f32,
            RATE,
            voice.len(),
        );
        for (sum, part) in voice.iter_mut().zip(part) {
            *sum += part;
        }
    }
    for percent in [50, 80, 150, 200] {
        let map = constant(percent, 4);
        let heard = side(&play(&map, 12_000..84_000, [&voice, &voice]), 0);
        let cents = detuned(&heard, 118.0);
        assert!(cents.abs() <= 6.0, "{percent}%: {cents} cents");
        for harmonic in [1, 2, 5, 12, 20, 24] {
            let kept = level(&heard, 118.0 * f64::from(harmonic)) * f64::from(harmonic) / 0.2;
            assert!(
                (0.7..1.05).contains(&kept),
                "{harmonic} at {percent}%: {kept}"
            );
        }
    }
}

#[test]
fn a_sample_is_the_same_from_every_seek_and_chunk() {
    let noise = pseudo_random_amplitude(48_000 * 8, 0.4);
    let hum = tone(173.0, 0.4, RATE, noise.len());
    let ramp = curve(
        &[(0, 0), (40, 20), (140, 190)],
        KeyframeInterpolation::EaseInOut,
    );
    for map in [constant(50, 3), constant(200, 6), constant(173, 5), ramp] {
        let whole = play(&map, 0..map.length, [&noise, &hum]);
        for from in [1, 959, 960, 92_159, 92_160, 100_001, map.length - 700] {
            let range = from..(from + 9_600).min(map.length);
            let same = range.start as usize * 2..range.end as usize * 2;
            let part = play(&map, range, [&noise, &hum]);
            assert!(part == whole[same], "from {from}");
        }
    }
}

#[test]
fn the_ends_meet_the_source_and_nothing_outside_the_trim_is_heard() {
    let noise = pseudo_random_amplitude(48_000 * 6, 0.4);
    for percent in [10, 50, 130, 200, 1_000] {
        let map = constant(percent, 4);
        let heard = side(&play(&map, 0..map.length, [&noise, &noise]), 0);
        let peak = heard.iter().fold(0.0_f32, |peak, at| peak.max(at.abs()));
        assert!(peak < 1.0, "{percent}%: {peak}");
        let close = |heard: f32, source: f32| (heard - source).abs() < 1e-3;
        assert!(
            close(heard[0], noise[map.source.start as usize]),
            "{percent}%"
        );
        let last = *heard.last().unwrap();
        assert!(
            close(last, noise[map.source.end as usize - 1]),
            "{percent}%"
        );
    }
    let mut tiny = constant(50, 1);
    tiny.source.end = tiny.source.start + 300;
    tiny.length = 600;
    let heard = play(&tiny, 0..600, [&noise, &noise]);
    assert_eq!(heard.len(), 1_200);
}

#[test]
fn backwards_at_full_speed_is_the_source_turned_round() {
    let noise = pseudo_random_amplitude(48_000 * 6, 0.4);
    let hum = tone(173.0, 0.4, RATE, noise.len());
    let reverse = |frames| {
        let mut map = curve(&[(0, 0), (frames, 90)], KeyframeInterpolation::Linear);
        let Speed::Curve { remap, .. } = &mut map.speed else {
            unreachable!()
        };
        **remap = remap.mirrored().unwrap();
        map
    };
    let map = reverse(90);
    let heard = play(&map, 0..map.length, [&noise, &hum]);
    for (channel, source) in [&noise, &hum].into_iter().enumerate() {
        let turned: Vec<_> = source[..90 * 1_600].iter().rev().copied().collect();
        let worst = (side(&heard, channel).iter().zip(&turned))
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max);
        assert!(worst < 1e-5, "{worst}");
    }
    let slow = reverse(180);
    let heard = play(&slow, 9_600..96_000, [&hum, &hum]);
    assert!(level(&side(&heard, 0), 173.0) > 0.37);
}

#[test]
fn jumping_between_held_frames_does_not_play_the_skipped_sound() {
    let hold = curve(&[(0, 30), (30, 34), (60, 31)], KeyframeInterpolation::Hold);
    let hum = tone(330.0, 0.5, RATE, 48_000 * 3);
    let mut flat = curve(
        &[(0, 30), (30, 34), (60, 34)],
        KeyframeInterpolation::Linear,
    );
    let Speed::Curve { remap, .. } = &mut flat.speed else {
        unreachable!()
    };
    remap.curve.keyframes[0].interpolation = KeyframeInterpolation::Hold;
    let mut tail = flat.clone();
    let Speed::Curve { remap, .. } = &mut tail.speed else {
        unreachable!()
    };
    remap.curve.keyframes.pop();
    for map in [hold, flat, tail] {
        let heard = play(&map, 0..map.length, [&hum, &hum]);
        assert!(heard.iter().all(|&sample| sample == 0.0), "{map:?}");
    }
}

#[test]
fn slow_motion_never_borrows_sound_across_a_hold_jump() {
    let mut skipped = vec![0.0; 96_000];
    skipped[30 * 1_600..34 * 1_600].fill(0.75);
    let signal = vec![0.5; skipped.len()];
    for travel in [3, 15] {
        for (points, hold, moving) in [
            ([(0, 30), (30, 34), (60, 34 + travel)], 0, 72_000),
            ([(0, 34), (30, 30), (60, 30 - travel)], 0, 72_000),
            ([(0, 30 - travel), (30, 30), (60, 34)], 1, 24_000),
            ([(0, 34 + travel), (30, 34), (60, 30)], 1, 24_000),
        ] {
            let mut map = curve(&points, KeyframeInterpolation::Linear);
            let Speed::Curve { remap, .. } = &mut map.speed else {
                unreachable!()
            };
            remap.curve.keyframes[hold].interpolation = KeyframeInterpolation::Hold;
            let heard = play(&map, 0..map.length, [&skipped, &signal]);
            let leak = heard
                .as_chunks::<2>()
                .0
                .iter()
                .filter(|pair| pair[0] != 0.0)
                .count();
            assert_eq!(leak, 0, "{points:?}");
            assert!(heard[moving * 2 + 1] > 0.49, "{points:?}");
        }
    }
}

#[test]
fn a_downward_hold_step_resumes_forward_at_the_new_frame() {
    let mut map = curve(
        &[(0, 34), (30, 30), (60, 60)],
        KeyframeInterpolation::Linear,
    );
    let Speed::Curve { remap, .. } = &mut map.speed else {
        unreachable!()
    };
    remap.curve.keyframes[0].interpolation = KeyframeInterpolation::Hold;
    let noise = pseudo_random_amplitude(96_000, 0.4);
    let heard = side(&play(&map, 0..map.length, [&noise, &noise]), 0);
    assert!(heard[..48_000].iter().all(|&sample| sample == 0.0));
    let resumed = 48_000 + map.hop() as usize;
    let worst = heard[resumed..]
        .iter()
        .zip(&noise[resumed..])
        .map(|(a, b)| (a - b).abs())
        .fold(0.0, f32::max);
    assert!(worst < 1e-5, "{worst}");
}

#[test]
fn a_ramp_keeps_the_pitch_and_a_freeze_is_silent() {
    let hum = tone(330.0, 0.5, RATE, 48_000 * 10);
    let bend = KeyframeInterpolation::EaseInOut;
    let ramp = curve(&[(0, 30), (60, 90), (120, 240)], bend);
    let heard = side(&play(&ramp, 9_600..84_000, [&hum, &hum]), 0);
    assert!(level(&heard, 330.0) > 0.4, "{}", level(&heard, 330.0));
    for shifted in [165.0, 495.0, 660.0] {
        assert!(level(&heard, shifted) < 0.02);
    }

    let hold = curve(
        &[(0, 0), (30, 30), (90, 30), (120, 60)],
        KeyframeInterpolation::Linear,
    );
    let heard = side(&play(&hold, 0..hold.length, [&hum, &hum]), 0);
    let edge = 2 * 960;
    assert!(
        heard[48_000 + edge..144_000 - edge]
            .iter()
            .all(|at| *at == 0.0)
    );
    for playing in [0..48_000 - edge, 144_000 + edge..192_000] {
        assert!(quietest(&heard[playing]) > 0.3);
    }
    let jump = heard.windows(2).map(|pair| (pair[1] - pair[0]).abs());
    assert!(jump.fold(0.0, f32::max) < 0.04);
}

#[test]
fn a_block_stays_within_its_reservation() {
    for rate in [8_000, 44_100, 47_999, 48_000, 192_000] {
        for percent in [10, 200, 1_000] {
            let mut map = TimeMap {
                rate,
                source: i64::from(rate)..41 * i64::from(rate),
                length: 40 * i64::from(rate) * 100 / i64::from(percent),
                ..constant(percent, 40)
            };
            if percent == 10 {
                map.length = (BLOCK_HOPS * 3 / 2 - 1) * map.hop() + (map.hop() - 1) / 2;
            }
            let search = Search::for_rate(rate);
            let width = 2 * search.radius.max(search.coarse) as usize + 1;
            let mut indices = vec![0, map.blocks() / 2, map.blocks() - 1];
            indices.dedup();
            for index in indices {
                let block = Block::plan(&map, index, 2, |wanted| {
                    Ok(vec![0.0; (wanted.end - wanted.start) as usize * 2])
                })
                .unwrap();
                let frames: usize = block
                    .grains
                    .iter()
                    .map(|grain| {
                        let window = grain.window(search.margin);
                        (window.end - window.start) as usize
                    })
                    .sum();
                let path = (block.grains.len() - 1) * width * size_of::<u16>();
                for channels in [1, 2] {
                    let held = frames * usize::from(channels) * size_of::<f32>() + path;
                    assert!(
                        held as u64 <= working_bytes(rate, channels),
                        "{rate} {percent}"
                    );
                }
            }
        }
    }
}

#[cfg(feature = "blood-audio")]
mod mixer;
