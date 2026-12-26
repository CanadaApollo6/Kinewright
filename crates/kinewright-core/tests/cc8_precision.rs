//! CC8 §14. The first legal HLG step and 0.001 nit both enter the binary16
//! subnormal range. Measure the PB1 round trip separately from PB3 and PB4.

use half::f16;
use kinewright_core::{
    display_to_scene, hlg_gamma, hlg_inverse_oetf, hlg_oetf, hlg_output, s_white, scene_to_display,
    scene_to_working,
};

const PEAK: f32 = 400.0;
const HALF_STEP: f64 = 1.0 / 16_777_216.0; // 2^-24
// Both 1/876 and 0.001 are in [2^-10, 2^-9).
const PAIR_LIMIT: f64 = 2.0 / 1_048_576.0;

fn gamma_400() -> f64 {
    1.2 + 0.42 * 0.4_f64.log10()
}

// These inputs round down. Both inverse maps increase, so no other half can
// recover the input more closely than one of its two bracketing neighbours.
fn check_neighbours(ideal: f64, input: f64, lower_bits: u16, recover: impl Fn(f64) -> f64) {
    let lower = f64::from(lower_bits) * HALF_STEP;
    let upper = lower + HALF_STEP;
    assert!(lower < ideal && ideal < upper && upper < 2.0_f64.powi(-14));
    assert!(ideal - lower < HALF_STEP / 2.0);
    assert!(upper - ideal > HALF_STEP / 2.0);
    assert!(input - recover(lower) > PAIR_LIMIT);
    assert!(recover(upper) - input > PAIR_LIMIT);
}

fn code(signal: f32) -> f64 {
    (64.0 + 876.0 * f64::from(signal)).round()
}

#[test]
fn hlg_code_65_survives_delivery_despite_the_pb1_pair_error() {
    let signal = 1.0_f64 / 876.0;
    let ideal = signal * signal / 3.0;
    let expected_nits = 400.0 * ideal.powf(gamma_400());
    check_neighbours(ideal, signal, 0x0007, |x| (3.0 * x).sqrt());

    let gamma = hlg_gamma(PEAK).unwrap();
    let white = s_white(PEAK, PEAK, gamma).unwrap();
    let scene = hlg_inverse_oetf(1.0 / 876.0).unwrap();
    let working = scene_to_working([scene; 3], white).unwrap()[0];
    let stored = f16::from_f32(working);
    assert_eq!(stored.to_bits(), 0x0007);
    assert!((stored.to_f64() - f64::from(working)).abs() <= HALF_STEP / 2.0);
    let returned = hlg_oetf(stored.to_f32() * white).unwrap();
    assert!((signal - f64::from(returned)).abs() > PAIR_LIMIT);
    assert!((f64::from(returned) - (3.0 * 7.0 * HALF_STEP).sqrt()).abs() < 1e-10);

    let delivery = |sample: f16| {
        let display = scene_to_display([sample.to_f32() * white; 3], PEAK, gamma).unwrap();
        let output = hlg_output(display, PEAK, gamma).unwrap();
        let error = (f64::from(display[0]) - expected_nits).abs();
        let codes = output.signal.map(code);
        (error, codes)
    };
    let (nits, codes) = delivery(stored);
    assert!(nits <= 0.05);
    let ideal_loss = expected_nits - 400.0 * (7.0 * HALF_STEP).powf(gamma_400());
    assert!((nits - ideal_loss).abs() < 1e-9);
    // Zero error on every channel meets both the 2-code and 0.5-mean gates.
    assert_eq!(codes.map(f64::to_bits), [65.0_f64.to_bits(); 3]);

    // Flushing to black still passes PB3 and the PB4 max, but loses code 65.
    let (black_error, black) = delivery(f16::ZERO);
    assert!(black_error <= 0.05);
    assert_eq!(black[0].to_bits(), 64.0_f64.to_bits());
    // A grossly wrong store must fail PB3 and both CE7 alternatives.
    let (bad_error, bad) = delivery(f16::from_bits(0x1000));
    assert!(bad_error > 0.05 && bad_error > 0.002 * expected_nits);
    assert!((bad[0] - 65.0).abs() > 2.0);
}

#[test]
fn near_black_display_exceeds_pb1_even_without_pq_conversion() {
    let input = 0.001_f64;
    let gamma = hlg_gamma(PEAK).unwrap();
    let scene = display_to_scene([0.001; 3], PEAK, gamma).unwrap();
    for (white, bits) in [(194_u16, 0x007f), (400, 0x003f)] {
        let ideal = (input / f64::from(white)).powf(1.0 / gamma_400());
        check_neighbours(ideal, input, bits, |x| {
            f64::from(white) * x.powf(gamma_400())
        });

        let sw = s_white(f32::from(white), PEAK, gamma).unwrap();
        let working = scene_to_working(scene, sw).unwrap();
        let stored = working.map(f16::from_f32);
        assert_eq!(stored.map(f16::to_bits), [bits; 3]);
        assert!((stored[0].to_f64() - f64::from(working[0])).abs() <= HALF_STEP / 2.0);
        let display = scene_to_display(stored.map(|x| x.to_f32() * sw), PEAK, gamma).unwrap();
        let error = (f64::from(display[0]) - input).abs();
        assert!(error > PAIR_LIMIT && error <= 0.05);
        let nearest = f64::from(bits) * HALF_STEP;
        let ideal_loss = input - f64::from(white) * nearest.powf(gamma_400());
        assert!((error - ideal_loss).abs() < 3e-9);
        let output = hlg_output(display, PEAK, gamma).unwrap();
        assert_eq!(
            output.signal.map(code).map(f64::to_bits),
            [67.0_f64.to_bits(); 3]
        );
    }
}
