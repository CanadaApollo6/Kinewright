//! One exposure holds stepped channels at its center and moves the others.

use super::{Fixture, animate, moving};
use crate::model::Draw;
use glam::Vec3;

fn close(got: Vec3, want: [f64; 3]) {
    let want = glam::DVec3::from(want);
    assert!(
        (got.as_dvec3() - want).abs().max_element() <= 1e-6,
        "{got} != {want}"
    );
}

fn bits(draws: &[Draw]) -> Vec<(usize, bool, [u32; 16])> {
    let bits = |draw: &Draw| draw.transform.to_cols_array().map(f32::to_bits);
    draws
        .iter()
        .map(|draw| (draw.primitive, draw.mirrored, bits(draw)))
        .collect()
}

#[test]
fn an_exposure_at_its_own_center_is_the_ordinary_pose() {
    let scene = moving().load().unwrap();
    for time in [-2., 0., 1., 1.5, 2., 2.75, 3. - 1e-9, 3., 8.] {
        let still = scene.pose(time).unwrap();
        assert_eq!(
            bits(&scene.exposure_pose(time, time).unwrap()),
            bits(&still)
        );
    }
}

#[test]
fn steps_hold_while_a_moving_ancestor_carries_them() {
    // The parent slides 4 and turns 120 degrees over 1..3 s. The child doubles in size at 3 s.
    let scene = moving().load().unwrap();
    let point = |seconds, center| {
        let draw = &scene.exposure_pose(seconds, center).unwrap()[0];
        draw.transform.transform_point3(Vec3::X)
    };
    let unit = std::f64::consts::FRAC_1_SQRT_2;
    let root = 3_f64.sqrt();
    // At 2 s the parent is at x 2, turned -60 degrees. The tip is at 2 or 3 along it.
    close(point(2., 2.), [2. * unit, -root * unit, 0.]);
    close(point(2., 3.), [2.5 * unit, -1.5 * root * unit, 0.]);
    // Past the last key the parent stays put, and the size still follows the center.
    close(point(3.5, 3. - 1e-9), [2. * unit, -root * unit, 0.]);
    close(point(3.5, 3.), [1.5 * unit, -1.5 * root * unit, 0.]);
    close(point(0.5, 8.), [2. * unit, 0., 0.]);
    for (seconds, center) in [(f64::NAN, 0.), (0., f64::NAN), (0., f64::INFINITY)] {
        assert!(scene.exposure_pose(seconds, center).is_err());
    }
}

#[test]
fn every_stepped_property_holds_and_curves_do_not() {
    let half = std::f32::consts::FRAC_1_SQRT_2;
    for (path, before, after, tip) in [
        (
            "translation",
            vec![0., 0., 0.],
            vec![5., 0., 0.],
            [1., 0., 0.],
        ),
        (
            "rotation",
            vec![0., 0., 0., 1.],
            vec![0., 0., half, half],
            [1., 0., 0.],
        ),
        ("scale", vec![1., 1., 1.], vec![-2., 1., 1.], [1., 0., 0.]),
    ] {
        let mut file = Fixture::triangle();
        let values = [before, after].concat();
        animate(&mut file, 0, path, "STEP", &[1., 2.], &values);
        let scene = file.load().unwrap();
        let unit = std::f64::consts::FRAC_1_SQRT_2;
        let early = &scene.exposure_pose(2.5, 1.5).unwrap()[0];
        close(
            early.transform.transform_point3(Vec3::X),
            tip.map(|v: f64| v * unit),
        );
        assert!(!early.mirrored);
        let late = &scene.exposure_pose(1.5, 2.).unwrap()[0];
        assert_eq!(late.mirrored, path == "scale");
        assert_eq!(
            bits(std::slice::from_ref(late)),
            bits(&scene.pose(2.).unwrap())
        );
    }
    // Zero tangents ease from 0 to 4. A quarter of the way in time is 0.15625 of the way in value.
    let mut file = Fixture::triangle();
    let mut values = [0.; 18];
    values[12] = 4.;
    animate(
        &mut file,
        0,
        "translation",
        "CUBICSPLINE",
        &[1., 3.],
        &values,
    );
    let scene = file.load().unwrap();
    let draw = &scene.exposure_pose(1.5, 3.).unwrap()[0];
    let unit = std::f64::consts::FRAC_1_SQRT_2;
    close(
        draw.transform.transform_point3(Vec3::ZERO),
        [0.625 * unit, 0., 0.],
    );
}

#[test]
fn a_flattened_step_is_kept_as_one_draw() {
    // Hiding a part by its scale must not change the number of draws during an exposure.
    let mut file = Fixture::triangle();
    animate(
        &mut file,
        0,
        "scale",
        "STEP",
        &[0., 1.],
        &[1., 1., 1., 0., 0., 0.],
    );
    let scene = file.load().unwrap();
    for (center, size) in [(0.9, 1.), (1., 0.)] {
        let draws = scene.exposure_pose(1., center).unwrap();
        assert_eq!(draws.len(), 1);
        let tip = draws[0].transform.transform_point3(Vec3::X);
        close(tip, [size * std::f64::consts::FRAC_1_SQRT_2, 0., 0.]);
    }
}
