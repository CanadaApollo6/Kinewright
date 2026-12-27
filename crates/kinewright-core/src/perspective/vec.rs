//! Pure `f64` vector and exact integer-rounding helpers with zero external dependencies.

pub(super) fn dot3(a: [f64; 3], b: [f64; 3]) -> f64 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

pub(super) fn cross3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub(super) fn add3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}

pub(super) fn sub3(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub(super) fn scale3(v: [f64; 3], s: f64) -> [f64; 3] {
    [v[0] * s, v[1] * s, v[2] * s]
}

pub(super) fn neg3(v: [f64; 3]) -> [f64; 3] {
    [-v[0], -v[1], -v[2]]
}

pub(super) fn norm3(v: [f64; 3]) -> f64 {
    v[0].hypot(v[1]).hypot(v[2])
}

pub(super) fn normalize3(v: [f64; 3]) -> Option<[f64; 3]> {
    let len = norm3(v);
    if !len.is_finite() || len == 0.0 {
        return None;
    }
    let out = scale3(v, len.recip());
    is_finite3(out).then_some(out)
}

pub(super) fn is_finite2(v: [f64; 2]) -> bool {
    v[0].is_finite() && v[1].is_finite()
}

pub(super) fn is_finite3(v: [f64; 3]) -> bool {
    v[0].is_finite() && v[1].is_finite() && v[2].is_finite()
}

/// Convert an exact integral `f64` inside `i32::MIN..=i32::MAX` to `i32` without `as` casts.
pub(super) fn integral_f64_to_i32(value: f64) -> Option<i32> {
    if !value.is_finite()
        || value.fract() != 0.0
        || value < f64::from(i32::MIN)
        || value > f64::from(i32::MAX)
    {
        return None;
    }
    if value == 0.0 {
        return Some(0);
    }
    let bits = value.to_bits();
    let negative = (bits >> 63) != 0;
    let biased_exp = i32::try_from((bits >> 52) & 0x7ff).ok()?;
    let exponent = biased_exp - 1023;
    let significand = (bits & ((1_u64 << 52) - 1)) | (1_u64 << 52);
    let shift = u32::try_from(52 - exponent).ok()?;
    let magnitude = significand >> shift;
    if negative {
        if magnitude == 1_u64 << 31 {
            Some(i32::MIN)
        } else {
            i32::try_from(magnitude).ok().map(|v| -v)
        }
    } else {
        i32::try_from(magnitude).ok()
    }
}

pub(super) fn round_to_i32(value: f64) -> Option<i32> {
    integral_f64_to_i32(value.round())
}

pub(super) fn floor_to_i32(value: f64) -> Option<i32> {
    integral_f64_to_i32(value.floor())
}

pub(super) fn ceil_to_i32(value: f64) -> Option<i32> {
    integral_f64_to_i32(value.ceil())
}

/// Convert any `i64` to `f64` without `as` casts (exact for all `|v| < 2^53`).
pub(super) fn i64_to_f64(value: i64) -> f64 {
    let high = i32::try_from(value >> 32).unwrap_or(0);
    let low = u32::try_from(value & 0xffff_ffff).unwrap_or(0);
    f64::from(high) * 4_294_967_296.0 + f64::from(low)
}
