use std::f64::consts::TAU;

use super::*;
use crate::multicam_fixtures::{Event, Recorder};

fn heard(event: &Event, recorder: &Recorder) -> Rises {
    // The matcher decodes to its own rate, so the samples are taken at it.
    Rises::of_samples(&event.recorded_by(recorder, SAMPLE_RATE))
}

fn compare(ours: &Rises, theirs: &Rises) -> SoundMatch {
    super::compare(ours, theirs, &ExportCancellation::default()).unwrap()
}

fn milliseconds_off(found: SoundMatch, expected_seconds: f64) -> f64 {
    let SoundMatch::Matched(offset) = found else {
        panic!("expected a match, got {found:?}");
    };
    #[allow(clippy::cast_precision_loss, reason = "a few seconds")]
    let measured = offset.offset_microseconds as f64 / 1_000.0;
    measured - expected_seconds * 1_000.0
}

#[test]
fn known_offsets_come_back_to_a_few_milliseconds() {
    let event = Event::talk(1, 60.0);
    let reference = Recorder::new(5.0, 50.0);
    let ours = heard(&event, &reference);
    let cases = [
        ("the same start", Recorder::new(5.0, 50.0)),
        ("later and shorter", Recorder::new(23.417, 12.0).far(0.021)),
        ("earlier", Recorder::new(1.283, 30.0).quiet(0.05)),
        ("runs past the end", Recorder::new(47.031, 13.0).noisy(0.02)),
    ];
    for (name, recorder) in cases {
        let found = compare(&ours, &heard(&event, &recorder));
        let error = milliseconds_off(found, recorder.start - reference.start);
        println!("{name}: {error:+.1} ms, {found:?}");
        // The far microphone hears everything 21 ms late, as if it had started
        // 21 ms sooner. Sound cannot say how far away it was.
        let late = recorder.delay * 1_000.0;
        assert!((error + late).abs() <= 6.0, "{name}: {error} ms");
    }
}

#[test]
fn the_answer_turns_round_with_the_recordings() {
    let event = Event::talk(2, 40.0);
    let first = heard(&event, &Recorder::new(0.0, 30.0));
    let second = heard(&event, &Recorder::new(8.5, 30.0));
    assert!(milliseconds_off(compare(&first, &second), 8.5).abs() <= 4.0);
    assert!(milliseconds_off(compare(&second, &first), -8.5).abs() <= 4.0);
}

#[test]
fn unrelated_recordings_are_refused() {
    for seed in 0..6 {
        let ours = heard(&Event::talk(10 + seed, 60.0), &Recorder::new(0.0, 60.0));
        let theirs = heard(&Event::talk(50 + seed, 40.0), &Recorder::new(0.0, 40.0));
        assert_eq!(compare(&ours, &theirs), SoundMatch::Unclear, "seed {seed}");
    }
}

#[test]
fn a_clock_that_runs_fast_is_refused_and_measured() {
    let event = Event::talk(3, 70.0);
    let ours = heard(&event, &Recorder::new(0.0, 60.0));
    let theirs = heard(&event, &Recorder::new(2.0, 60.0).clock(1.003));
    let found = compare(&ours, &theirs);
    println!("0.3% fast: {found:?}");
    let SoundMatch::Drifts(offset) = found else {
        panic!("expected drift, got {found:?}");
    };
    // Over the 58 shared seconds 0.3% comes to 174 ms.
    assert!((offset.drift_microseconds.abs() - 174_000).abs() < 12_000);

    let steady = heard(&event, &Recorder::new(2.0, 60.0).clock(1.000_05));
    assert!(matches!(compare(&ours, &steady), SoundMatch::Matched(_)));
}

#[test]
fn a_repeating_beat_has_no_single_place() {
    let beat = |seconds: usize| {
        (0..seconds * 8_000)
            .map(|sample| {
                #[allow(clippy::cast_precision_loss, reason = "a short fixture")]
                let into = (sample % 4_000) as f64 / 8_000.0;
                #[allow(clippy::cast_possible_truncation, reason = "a sample")]
                let value = ((TAU * 440.0 * into).sin() * (-into * 30.0).exp() * 0.5) as f32;
                value
            })
            .collect::<Vec<_>>()
    };
    let (ours, theirs) = (Rises::of_samples(&beat(30)), Rises::of_samples(&beat(20)));
    assert_eq!(compare(&ours, &theirs), SoundMatch::Unclear);
}

#[test]
fn silence_and_very_short_recordings_are_refused() {
    let event = Event::talk(4, 20.0);
    let ours = heard(&event, &Recorder::new(0.0, 20.0));
    let silent = Rises::of_samples(&vec![0.0; 80_000]);
    assert_eq!(compare(&ours, &silent), SoundMatch::Unclear);
    assert_eq!(compare(&silent, &silent), SoundMatch::Unclear);
    let short = heard(&event, &Recorder::new(4.0, 2.0));
    assert_eq!(compare(&ours, &short), SoundMatch::TooShort);
    let nothing = Rises::of_samples(&[]);
    assert_eq!(compare(&ours, &nothing), SoundMatch::TooShort);
}

#[allow(clippy::cast_precision_loss, reason = "a short fixture")]
#[allow(clippy::cast_possible_truncation, reason = "a sample")]
fn made_of(seconds: usize, sound: impl Fn(f64) -> f64) -> Rises {
    let samples = (0..seconds * 8_000).map(|sample| sound(sample as f64 / 8_000.0) as f32);
    Rises::of_samples(&samples.collect::<Vec<_>>())
}

#[test]
fn constant_tones_are_refused() {
    let hum = |hertz: f64, level: f64, phase: f64| {
        move |at: f64| {
            level
                * ((TAU * hertz * at + phase).sin()
                    + 0.4 * (TAU * 3.0 * hertz * at).sin()
                    + 0.2 * (TAU * 11.0 * hertz * at + phase).sin())
        }
    };
    // Plain tones and mains hum, against each other and themselves.
    let mut tones = Vec::new();
    for hertz in [50.0, 100.0, 250.0, 440.0, 1_000.0, 2_700.0] {
        for phase in [0.0, 1.1] {
            let plain = move |at: f64| 0.3 * (TAU * hertz * at + phase).sin();
            tones.push((format!("{hertz} Hz plain"), made_of(24, plain)));
        }
        tones.push((format!("{hertz} Hz hum"), made_of(16, hum(hertz, 0.4, 0.7))));
        // Short enough to be judged by a single stretch.
        tones.push((
            format!("{hertz} Hz short"),
            made_of(8, hum(hertz, 0.4, 0.2)),
        ));
    }
    let mut taken = Vec::new();
    for (index, (ours, first)) in tones.iter().enumerate() {
        for (theirs, second) in &tones[index..] {
            let found = compare(first, second);
            if found != SoundMatch::Unclear {
                taken.push(format!("{ours} with {theirs}: {found:?}"));
            }
        }
    }
    assert!(taken.is_empty(), "{} taken: {taken:#?}", taken.len());
    // One switched on during both recordings is a single event, not a match.
    let begun = |start: f64| {
        let hum = hum(50.0, 0.4, 0.0);
        move |at: f64| if at < start { 0.0 } else { hum(at) }
    };
    let found = compare(&made_of(30, begun(12.0)), &made_of(20, begun(5.0)));
    assert_eq!(found, SoundMatch::Unclear);
}

#[test]
fn a_loop_is_refused_however_much_of_it_is_shared() {
    let event = Event::talk(5, 20.0);
    let once = event.recorded_by(&Recorder::new(0.0, 16.0), SAMPLE_RATE);
    let piece = |start: usize, seconds: usize| {
        let samples = once.iter().copied().cycle();
        let samples = samples.skip(start * 8_000).take(seconds * 8_000);
        Rises::of_samples(&samples.collect::<Vec<_>>())
    };
    for (start, seconds) in [(16, 36), (16, 24), (5, 36), (0, 60)] {
        assert_eq!(
            compare(&piece(0, 36), &piece(start, seconds)),
            SoundMatch::Unclear,
            "{seconds} s from {start} s"
        );
    }
}

#[test]
fn a_short_overlap_is_right_or_refused() {
    let event = Event::talk(6, 90.0);
    let ours = heard(&event, &Recorder::new(0.0, 40.0));
    for shared in [0.5, 1.0, 2.0, 2.9, 4.0, 6.0, 10.0] {
        let start = 40.0 - shared;
        let found = compare(&ours, &heard(&event, &Recorder::new(start, 40.0)));
        println!("{shared} s shared: {found:?}");
        if matches!(found, SoundMatch::Matched(_)) {
            assert!(milliseconds_off(found, start).abs() <= 6.0, "{shared} s");
        } else {
            assert_eq!(found, SoundMatch::Unclear, "{shared} s");
            assert!(shared < 10.0, "ten seconds is plenty");
        }
    }
}

#[test]
fn silence_with_a_little_noise_is_refused() {
    let quiet = Event::talk(9, 0.05);
    let ours = heard(&quiet, &Recorder::new(1.0, 40.0));
    let theirs = heard(&quiet, &Recorder::new(3.0, 30.0));
    assert_eq!(compare(&ours, &theirs), SoundMatch::Unclear);
}

/// Cancelling is noticed after decoding too, in both ways of matching.
#[test]
fn a_cancelled_match_stops_between_its_steps() {
    let event = Event::talk(11, 40.0);
    let ours = heard(&event, &Recorder::new(0.0, 40.0));
    let cancelled = ExportCancellation::default();
    cancelled.cancel();
    let stopped = |found| matches!(found, Err(MediaError::Cancelled));
    assert!(stopped(super::compare(&ours, &ours, &cancelled)));
    assert!(matches!(
        creeping(&ours.coarse, &ours.coarse, &cancelled),
        Err(MediaError::Cancelled)
    ));
}

/// The transforms are only a faster way to work out these sums.
#[test]
fn the_fast_sums_equal_the_plain_ones() {
    let event = Event::talk(12, 130.0);
    let long = heard(&event, &Recorder::new(0.0, 120.0)).coarse;
    let short = heard(&event, &Recorder::new(31.0, 14.0)).coarse;
    let plain = |places: &Places, other: &[f64], index: usize| {
        let (ours, theirs) = places.shared(index);
        let (ours, theirs) = (&long[ours], &other[theirs]);
        let sum = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
        strength(
            sum(ours, theirs),
            sum(ours, ours),
            sum(theirs, theirs),
            ours.len(),
        )
    };
    let whole = Places::whole(&long, &short, &ExportCancellation::default()).unwrap();
    for index in (LEAST_OVERLAP..whole.strengths.len() - LEAST_OVERLAP).step_by(311) {
        assert!((whole.strengths[index] - plain(&whole, &short, index)).abs() < 1.0e-6);
    }
    let piece = &short[100..100 + PIECE];
    let places = Blocks::of(&long).unwrap().places(piece);
    assert_eq!(places.strengths.len(), long.len() - PIECE + 1);
    // Both sides of where one block ends and the next begins.
    for index in (0..places.strengths.len()).step_by(233).chain(7_185..7_200) {
        assert!((places.strengths[index] - plain(&places, piece, index)).abs() < 1.0e-6);
    }
}
