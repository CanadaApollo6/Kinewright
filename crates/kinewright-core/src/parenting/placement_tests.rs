use super::*;
use crate::{EffectId, ParamValue};

const HD: (u32, u32) = (1920, 1080);

fn transform(parameters: &[(&str, i64)]) -> Effect {
    Effect {
        id: EffectId(1),
        name: "transform".to_owned(),
        parameters: (parameters.iter())
            .map(|(name, value)| ((*name).to_owned(), ParamValue::Integer(*value)))
            .collect(),
        keyframes: std::collections::BTreeMap::new(),
        enabled: true,
        enabled_curve: None,
    }
}

fn of(parameters: &[(&str, i64)]) -> Placement {
    Placement::of(&[transform(parameters)], TimeCode::ZERO, HD)
}

#[test]
fn every_angle_matches_floating_point_and_quarter_turns_are_exact() {
    for angle in -36_000..=36_000 {
        let (sin, cos) = sin_cos(angle);
        let (want_sin, want_cos) = (f64::from(i32::try_from(angle).unwrap()) / 100.0)
            .to_radians()
            .sin_cos();
        for (got, want) in [(sin, want_sin), (cos, want_cos)] {
            #[allow(clippy::cast_precision_loss)]
            let got = got as f64 / ONE as f64;
            assert!((got - want).abs() < 4e-12, "{angle}: {got} {want}");
        }
    }
    assert_eq!(
        [0, 9_000, 18_000, 27_000, 36_000, -9_000].map(sin_cos),
        [
            (0, ONE),
            (ONE, 0),
            (0, -ONE),
            (-ONE, 0),
            (0, ONE),
            (-ONE, 0)
        ]
    );
}

#[test]
fn transforms_add_up_and_a_switched_off_one_does_nothing() {
    let half = transform(&[("scale_percent", 50), ("anchor_x_basis_points", 0)]);
    let right = transform(&[("x_percent", 10), ("scale_percent", 50)]);
    let mut off = transform(&[("scale_percent", 300)]);
    off.enabled = false;
    let both = Placement::of(&[half, right, off], TimeCode::ZERO, HD);
    // The second one's anchor, the middle, is the one that counts.
    assert_eq!(
        both,
        of(&[("scale_percent", 25), ("x_basis_points", 1_000)])
    );
    assert_eq!(of(&[]), Placement::FULL_FRAME);
}

#[test]
fn an_offset_that_does_nothing_is_stored_as_none() {
    let turned = of(&[("rotation_centidegrees", 3_712), ("x_basis_points", 1_234)]);
    let back = turned.inverse().unwrap();
    assert_eq!(turned.after(&back).stored(HD), Some(ParentOffset::NONE));
    assert_eq!(back.after(&turned).stored(HD), Some(ParentOffset::NONE));
}

#[test]
fn extreme_scales_saturate_instead_of_overflowing() {
    let largest = [
        ("scale_percent", 400),
        ("scale_x_percent", 400),
        ("scale_y_percent", 400),
        ("scale_fine_hundredths", 40_000),
        ("x_percent", 100),
        ("rotation_centidegrees", 4_500),
        ("anchor_x_basis_points", 10_000),
    ];
    let mut grown = Placement::FULL_FRAME;
    for _ in 0..40 {
        grown = grown.after(&of(&largest));
    }
    assert!(grown.turn.iter().all(|part| part.abs() <= LIMIT));
    let smallest = largest.map(|(name, value)| (name, if value > 100 { 1 } else { value }));
    let mut shrunk = Placement::FULL_FRAME;
    for _ in 0..8 {
        shrunk = shrunk.after(&of(&smallest));
    }
    assert_eq!(shrunk.inverse(), None);
    for turn in [[0; 4], [i64::MAX, 0, 0, 1], [-1, 0, 0, 1]] {
        let offset = ParentOffset {
            turn,
            ..ParentOffset::NONE
        };
        assert!(!offset.is_usable(), "{turn:?}");
    }
}
