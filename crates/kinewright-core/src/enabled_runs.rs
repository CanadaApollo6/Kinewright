//! The stretches of frames at which a keyed switch is on, found without
//! looking at each frame.

use crate::{AutomationCurve, Keyframe, KeyframeInterpolation, TimeCode, value_at_keys};

/// The runs of `[start, end)` at which `curve` is 1 or more.
///
/// Between two keys that are 0 and 1 the switch flips once, and the frame is
/// found by halving. Every ease only goes forward, except that rounding can
/// take `EaseInOut` back by a millionth, which is never where a switch flips.
/// A curve no project can hold is looked at frame by frame.
pub(crate) fn enabled_runs(
    curve: &AutomationCurve,
    start: TimeCode,
    end: TimeCode,
) -> Vec<(TimeCode, TimeCode)> {
    let keys = curve.keyframes.as_slice();
    let mut runs = Runs(Vec::new());
    let ([first, ..], [.., last]) = (keys, keys) else {
        return runs.0;
    };
    let legal = keys.iter().all(|key| (0..=1).contains(&key.value))
        && keys.windows(2).all(|pair| pair[0].at < pair[1].at)
        && last.at.0.checked_sub(first.at.0).is_some();
    if !legal {
        runs.walk(keys, start.0, end.0);
        return runs.0;
    }
    positive_runs(curve, start, end)
}

/// Validated, ordered, non-negative controls (switches and node mix).
/// Only crossings of zero change whether a control participates.
pub(crate) fn positive_runs(
    curve: &AutomationCurve,
    start: TimeCode,
    end: TimeCode,
) -> Vec<(TimeCode, TimeCode)> {
    let keys = &curve.keyframes;
    let mut runs = Runs(Vec::new());
    let ([first, ..], [.., last]) = (keys.as_slice(), keys.as_slice()) else {
        return runs.0;
    };
    if is_on(first.value) {
        runs.add(start.0, end.0.min(first.at.0));
    }
    let from = keys.partition_point(|key| key.at <= start);
    for pair in keys[from.saturating_sub(1)..].windows(2) {
        if pair[0].at >= end {
            break;
        }
        runs.between(pair, start.0.max(pair[0].at.0), end.0.min(pair[1].at.0));
    }
    if is_on(last.value) {
        runs.add(start.0.max(last.at.0), end.0);
    }
    runs.0
}

fn is_on(value: i64) -> bool {
    value >= 1
}

fn is_on_at(keys: &[Keyframe], frame: i64) -> bool {
    #[cfg(test)]
    tests::LOOKS.set(tests::LOOKS.get() + 1);
    value_at_keys(keys, frame).is_some_and(is_on)
}

struct Runs(Vec<(TimeCode, TimeCode)>);

impl Runs {
    /// On from `start` to `end`, after the runs there are.
    fn add(&mut self, start: i64, end: i64) {
        if start >= end {
            return;
        }
        match self.0.last_mut() {
            Some(last) if last.1.0 == start => last.1 = TimeCode(end),
            _ => self.0.push((TimeCode(start), TimeCode(end))),
        }
    }

    fn walk(&mut self, keys: &[Keyframe], start: i64, end: i64) {
        for frame in start..end {
            if is_on_at(keys, frame) {
                self.add(frame, frame + 1);
            }
        }
    }

    /// The part from `start` to `end` of what lies between two keys.
    fn between(&mut self, pair: &[Keyframe], start: i64, end: i64) {
        let (from, to) = (pair[0], pair[1]);
        if from.interpolation == KeyframeInterpolation::Hold {
            if is_on(from.value) {
                self.add(start, end);
            }
            return;
        }
        let on_last = is_on(to.value);
        let flips = if is_on(from.value) == on_last {
            start
        } else {
            let (mut before, mut after) = (start, end);
            while before < after {
                let middle = before + (after - before) / 2;
                if is_on_at(pair, middle) == on_last {
                    after = middle;
                } else {
                    before = middle + 1;
                }
            }
            before
        };
        if on_last {
            self.add(flips, end);
        } else {
            self.add(start, flips);
        }
    }
}

#[cfg(test)]
#[path = "enabled_runs_tests.rs"]
pub(crate) mod tests;
