//! Keep the part below a thousandth when a freeze or reversal moves a
//! straight speed line to another recording, possibly at a different rate.

use super::{Leader, SpeedLine};
use crate::{OpError, TimeCode, TimeRemap, TimeRemapFractions, audible::gcd};
use std::ops::Range;

fn common(a: u64, b: u64) -> Result<u64, OpError> {
    (a / gcd(a, b)).checked_mul(b).ok_or(OpError::TimeOverflow)
}

fn unit(remap: &TimeRemap) -> u64 {
    remap.fractions.as_ref().map_or(1, |p| p.divisor)
}

/// The position on the given recording, in units of 1 / divisor
/// thousandths of a frame. The divisor is a multiple of its own.
fn at(remap: &TimeRemap, local: i64, divisor: u64) -> i128 {
    let (place, part) = remap.split_position(TimeCode(local));
    i128::from(place) * i128::from(divisor) + i128::from(part) * i128::from(divisor / unit(remap))
}

fn anchor(line: &SpeedLine, remap: &TimeRemap, local: i64, divisor: u64) -> i128 {
    let position = at(remap, local, divisor);
    line.end.map_or(position, |end| {
        position.min(i128::from(end - 1) * i128::from(divisor))
    })
}

pub(super) fn carry(
    joined: &mut TimeRemap,
    leader: &Leader<'_>,
    theirs: &SpeedLine,
    ours: &SpeedLine,
    later: i64,
    start: i64,
    shared: Range<i64>,
) -> Result<(), OpError> {
    let (mut old, mut new, mut own) = (leader.was.whole(), theirs.whole(), ours.whole());
    if old.fractions.is_none() && new.fractions.is_none() && own.fractions.is_none() {
        return Ok(());
    }
    let (a, b) = (ours.source_rate, theirs.source_rate);
    let top = u64::from(a.numerator()) * u64::from(b.denominator());
    let bottom = u64::from(a.denominator()) * u64::from(b.numerator());
    let factor = gcd(top, bottom);
    let scale_for = |old: &TimeRemap, new: &TimeRemap, own: &TimeRemap| -> Result<_, OpError> {
        let unit_in = common(unit(old), unit(new))?;
        // Cancel the rate against the input unit before choosing the
        // common denominator for the shared section and the untouched ends.
        let cancel = gcd(top / factor, unit_in);
        let converted = (unit_in / cancel)
            .checked_mul(bottom / factor)
            .ok_or(OpError::TimeOverflow)?;
        let divisor = common(converted, unit(own))?;
        let scale = i128::from(top / factor / cancel)
            .checked_mul(i128::from(divisor / converted))
            .ok_or(OpError::TimeOverflow)?;
        Ok((unit_in, divisor, scale))
    };
    // Keep the input precision for positions between keys. If their
    // common unit overflows, first cancel redundant factors on all three.
    let (unit_in, divisor, scale) = scale_for(&old, &new, &own).or_else(|_| {
        old.reduce_units();
        new.reduce_units();
        own.reduce_units();
        scale_for(&old, &new, &own)
    })?;
    let meets = (-later).max(0);
    let from = anchor(leader.was, &old, meets, unit_in);
    let here = anchor(ours, &own, meets + later, divisor);
    let mut parts = Vec::with_capacity(joined.curve.keyframes.len());
    for key in &mut joined.curve.keyframes {
        let time = key.at.0 + start;
        let exact = if shared.contains(&time) {
            let distance = at(&new, time, unit_in) - from;
            distance
                .checked_mul(scale)
                .and_then(|v| here.checked_add(v))
                .ok_or(OpError::TimeOverflow)?
        } else {
            let offset = if time >= shared.end {
                leader.grown()
            } else {
                0
            };
            at(&own, time + later - offset, divisor)
        };
        key.value = i64::try_from(exact.div_euclid(i128::from(divisor)))
            .map_err(|_| OpError::TimeOverflow)?;
        parts.push(
            u64::try_from(exact.rem_euclid(i128::from(divisor))).expect("less than one unit"),
        );
    }
    joined.fractions = TimeRemapFractions::for_points(divisor, parts.into_iter());
    Ok(())
}
