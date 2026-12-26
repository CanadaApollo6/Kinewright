//! Keep the part below a thousandth when a freeze or reversal moves a
//! straight speed line to another recording, possibly at a different rate.

use super::{Leader, SpeedLine};
use crate::{OpError, TimeCode, TimeRemap, TimeRemapFractions, audible::gcd};
use crate::{time::gcd_i128, time_remap::weighted_units};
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

// The recordings can meet between two points. Keep the interpolation
// remainder separate until the source rate and common offset cancel.
// The temporary unit of a midpoint can exceed the stored u64 divisor.
struct Join {
    position: i128,
    residue: i128,
    span: i128,
    unit: u64,
}

impl Join {
    fn at(line: &SpeedLine, remap: &TimeRemap, local: i64, divisor: u64) -> Self {
        let (whole, part, residue, span) = remap.position_with_residue(TimeCode(local));
        if let Some(end) = line.end
            && whole >= end - 1
        {
            return Self {
                position: i128::from(end - 1) * i128::from(divisor),
                residue: 0,
                span: 1,
                unit: divisor,
            };
        }
        let multiple = divisor / unit(remap);
        let (carry, rest) = weighted_units(residue, multiple, span);
        let cancel = gcd_i128(rest, span);
        Self {
            position: i128::from(whole) * i128::from(divisor)
                + i128::from(part) * i128::from(multiple)
                + carry,
            residue: rest / cancel,
            span: span / cancel,
            unit: divisor,
        }
    }

    // Express the remainder in a common unit for both starts. The two
    // factors fit u64 separately. The whole part of their product fits u128
    // because the input is strictly below one.
    fn scaled_residue(&self, rate: u64, other: u64) -> (u128, (i128, i128)) {
        let (whole, part) = weighted_units(self.residue, rate, self.span);
        let (more, rest) = weighted_units(part, other, self.span);
        let reduce = gcd_i128(rest, self.span);
        let places = whole.cast_unsigned() * u128::from(other) + more.cast_unsigned();
        (places, (rest / reduce, self.span / reduce))
    }

    // Subtract the two origins before storing either one. In common units
    // their fractional tails can cancel even if the rate leaves a whole
    // unit between them. The common denominator is unit * here.unit * bottom.
    fn cancel_origins(&mut self, here: &mut Self, top: u64, bottom: u64) {
        if self.residue == 0 || here.residue == 0 {
            return;
        }
        let (from, a) = self.scaled_residue(top, here.unit);
        let (to, b) = here.scaled_residue(bottom, self.unit);
        if a != b {
            return;
        }
        // Cancel the two factors separately before multiplying by here.unit.
        let mut shift = from.abs_diff(to);
        let mut unit = here.unit;
        for factor in [self.unit, bottom] {
            let reduce = gcd(
                factor,
                u64::try_from(shift % u128::from(factor)).expect("less than the factor"),
            );
            shift /= u128::from(reduce);
            let Some(next) = unit.checked_mul(factor / reduce) else {
                return;
            };
            unit = next;
        }
        let Ok(shift) = i128::try_from(shift) else {
            return;
        };
        let pos = here.position * i128::from(unit / here.unit);
        let Some(position) = pos.checked_add(if from > to { -shift } else { shift }) else {
            return;
        };
        here.position = position;
        here.unit = unit;
        here.residue = 0;
        here.span = 1;
        self.residue = 0;
        self.span = 1;
    }

    // Convert (distance * span - residue) / (unit * span) at top / bottom.
    // Cancel the origin shared by both keys and the join before multiplying
    // by the span. Only the remainder modulo the unit is needed to do so.
    fn displacement(&self, point: i128, top: u64, bottom: u64) -> Result<(i128, u64), OpError> {
        let mut distance = point - self.position;
        let mut offset = -self.residue;
        // Keep the numerator as distance * span + offset. A long cubic
        // can overflow i128 before the two denominators are reduced.
        let mut cancel = |by: i128| {
            let rest = u64::try_from(distance.rem_euclid(by)).expect("less than the divisor");
            let (_, rem) = weighted_units(self.span, rest, by);
            let factor = gcd_i128((rem + offset).rem_euclid(by), by);
            if factor > 1 {
                let rest =
                    u64::try_from(distance.rem_euclid(factor)).expect("less than the factor");
                let (whole, part) = weighted_units(self.span, rest, factor);
                distance = distance.div_euclid(factor);
                offset = whole + (part + offset) / factor;
            }
            by / factor
        };
        let unit = cancel(i128::from(self.unit));
        let bottom = cancel(i128::from(bottom));
        let rate = i128::from(top);
        let steps = gcd_i128(self.span, rate);
        let units = gcd_i128(unit, rate / steps);
        let divisor = (self.span / steps)
            .checked_mul(unit / units)
            .and_then(|v| v.checked_mul(bottom))
            .and_then(|v| u64::try_from(v).ok())
            .ok_or(OpError::TimeOverflow)?;
        let places = distance
            .checked_mul(self.span)
            .and_then(|v| v.checked_add(offset))
            .and_then(|v| v.checked_mul(rate / steps / units))
            .ok_or(OpError::TimeOverflow)?;
        Ok((places, divisor))
    }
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
    let meets = (-later).max(0);
    old.reduce_units();
    new.reduce_units();
    own.reduce_units();
    let unit_in = common(unit(&old), unit(&new))?;
    let mut from = Join::at(leader.was, &old, meets, unit_in);
    let mut here = Join::at(ours, &own, meets + later, unit(&own));
    // Keep a fitting common unit. Combining the two fractional origins
    // first can remove a factor needed to cancel the next displacement.
    // When either origin is too fine on its own, subtract them and retry
    // before writing any of the converted keys.
    let convert = |from: &Join, here: &Join| {
        let (origin, original) = here.displacement(0, 1, 1)?;
        let mut divisor = common(unit(&own), original)?;
        let mut places = Vec::with_capacity(joined.curve.keyframes.len());
        for key in &joined.curve.keyframes {
            let time = key.at.0 + start;
            let value = if shared.contains(&time) {
                let moved =
                    from.displacement(at(&new, time, unit_in), top / factor, bottom / factor)?;
                divisor = common(divisor, moved.1)?;
                Some(moved)
            } else {
                None
            };
            places.push(value);
        }
        let here = -origin * i128::from(divisor / original);
        Ok::<_, OpError>((here, divisor, places))
    };
    let (here, divisor, places) = match convert(&from, &here) {
        Err(OpError::TimeOverflow) if from.residue != 0 && here.residue != 0 => {
            from.cancel_origins(&mut here, top / factor, bottom / factor);
            convert(&from, &here)?
        }
        result => result?,
    };
    let mut parts = Vec::with_capacity(joined.curve.keyframes.len());
    for (key, moved) in joined.curve.keyframes.iter_mut().zip(places) {
        let exact = if let Some((distance, by)) = moved {
            distance
                .checked_mul(i128::from(divisor / by))
                .and_then(|v| here.checked_add(v))
                .ok_or(OpError::TimeOverflow)?
        } else {
            let time = key.at.0 + start;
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
