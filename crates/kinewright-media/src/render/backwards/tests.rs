use super::*;

/// A clip of `last + 1` source frames played backwards at `speed` hundredths
/// of its rate: what project frame `at` needs.
fn times(last: i64, speed: i64, blend: bool, at: i64) -> Vec<i64> {
    let place = last * 100 - at * speed;
    let (frame, part) = (place.div_euclid(100), place.rem_euclid(100));
    if place < 0 {
        Vec::new()
    } else if blend && part > 0 {
        vec![frame, frame + 1]
    } else {
        vec![frame]
    }
}

/// What the readers are asked for on each project frame, as
/// `reader_demand_with_inputs` works it out.
fn asked(speed: i64, blend: bool, window: usize) -> Vec<(Vec<i64>, Vec<i64>)> {
    let frames = 24_000 / speed;
    let wanted = |at| times(239, speed, blend, at);
    (0..frames)
        .map(|at| {
            let required = wanted(at);
            let mut ahead: Vec<Ahead> = Vec::new();
            for frame in at + 1..=(at + 15).min(frames) {
                for time in wanted(frame) {
                    if !required.contains(&time) && !ahead.iter().any(|it| it.time == time) {
                        ahead.push(Ahead { time, frame });
                    }
                }
            }
            ahead.truncate(window.saturating_sub(required.len()));
            whole_runs(at, &required, window, &mut ahead);
            (required, ahead.into_iter().map(|it| it.time).collect())
        })
        .collect()
}

/// How often the readers go back: once for each project frame that asks for
/// something nobody has read yet.
fn runs(speed: i64, blend: bool, window: usize) -> usize {
    let mut read = std::collections::BTreeSet::new();
    let asked = asked(speed, blend, window);
    let new = |(required, ahead): &(Vec<i64>, Vec<i64>)| {
        let mut new = false;
        for time in required.iter().chain(ahead) {
            new |= read.insert(*time);
        }
        new
    };
    asked.iter().map(new).filter(|new| *new).count()
}

#[test]
fn every_speed_is_read_in_runs() {
    for blend in [false, true] {
        for speed in [25, 50, 90, 100, 110, 150, 200, 201, 350, 1_000] {
            let shown = asked(speed, blend, 16).len();
            let runs = runs(speed, blend, 16);
            // A blended frame needs two, so half as many project frames fit.
            assert!(
                runs * 3 <= shown + 9,
                "-{speed}% {blend}: {runs} of {shown}"
            );
        }
    }
    assert_eq!(runs(100, false, 16), 29);
    assert_eq!(runs(200, false, 16), 14);
    assert_eq!(runs(350, false, 16), 8);
}

/// Three frames are the fewest that leave room for a run.
#[test]
fn a_small_window_reads_two_frames_at_a_time() {
    for speed in [100, 200, 350] {
        let shown = asked(speed, false, 3).len();
        let runs = runs(speed, false, 3);
        assert!(runs <= shown / 2 + 2, "-{speed}%: {runs} of {shown}");
    }
    // With no room there is nothing to line up, and every frame is still asked
    // for in time.
    for (blend, window) in [(false, 1), (false, 2), (true, 2), (true, 3)] {
        for (at, (required, _)) in asked(100, blend, window).iter().enumerate() {
            assert_eq!(*required, times(239, 100, blend, at.try_into().unwrap()));
        }
    }
}

#[test]
fn a_clip_playing_forwards_keeps_its_lookahead() {
    let ahead = |times: &[i64]| -> Vec<Ahead> {
        (1..)
            .zip(times)
            .map(|(frame, time)| Ahead { time: *time, frame })
            .collect()
    };
    // Forwards, a cut to an earlier part, and a turn.
    for times in [&[11, 12, 13][..], &[2, 3, 4], &[2, 3], &[9, 8, 9, 10]] {
        let mut kept = ahead(times);
        whole_runs(0, &[10], 16, &mut kept);
        assert_eq!(kept, ahead(times));
    }
}
