use std::f64::consts::TAU;

use super::*;
use crate::multicam_fixtures::{Event, Recorder};

fn heard(event: &Event, recorder: &Recorder) -> Rises {
    // The matcher decodes to its own rate, so the samples are taken at it.
    Rises::of_samples(&event.recorded_by(recorder, SAMPLE_RATE))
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
