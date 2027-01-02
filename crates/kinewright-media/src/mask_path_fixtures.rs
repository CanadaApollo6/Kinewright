use kinewright_core::{BlendMode, Clip, Effect, Rational, mask_path, mask_path_parameter_names};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    mask_window_fixtures::coverage,
    mo2_fixtures::{BLUE, GREY, H, ORANGE, W, document, effect, opacity, solid},
    mo3_fixtures::{difference, working},
    mo5_fixtures::{exports_as_it_previews, moving, plate},
    render::FrameRenderer,
};

const WAVY: [(&str, i64); 35] = [
    ("path_count", 5),
    ("center_x_percent", 45),
    ("center_y_percent", 55),
    ("width_percent", 70),
    ("height_percent", 80),
    ("path0_x", 0),
    ("path0_y", -12_000),
    ("path0_in_x", -3_000),
    ("path0_in_y", -12_000),
    ("path0_out_x", 3_000),
    ("path0_out_y", -12_000),
    ("path1_x", 9_000),
    ("path1_y", -1_000),
    ("path1_in_x", 9_000),
    ("path1_in_y", -7_000),
    ("path1_out_x", 2_000),
    ("path1_out_y", 2_000),
    ("path2_x", 8_000),
    ("path2_y", 9_000),
    ("path2_in_x", 12_000),
    ("path2_in_y", 6_000),
    ("path2_out_x", 4_000),
    ("path2_out_y", 12_000),
    ("path3_x", -6_000),
    ("path3_y", 7_000),
    ("path3_in_x", 0),
    ("path3_in_y", 2_000),
    ("path3_out_x", -12_000),
    ("path3_out_y", 12_000),
    ("path4_x", -10_000),
    ("path4_y", -3_000),
    ("path4_in_x", -12_000),
    ("path4_in_y", 2_000),
    ("path4_out_x", -8_000),
    ("path4_out_y", -9_000),
];

fn renderer() -> Option<FrameRenderer> {
    fixture_gpu_or_skip().map(FrameRenderer::legacy_fixture)
}

fn path(parameters: &[(&str, i64)]) -> Effect {
    let mut all = vec![("shape_token", 3)];
    all.extend_from_slice(parameters);
    effect(1, "mask", &all)
}

fn knotted(knots: &[[i64; 6]]) -> Effect {
    let count = i64::try_from(knots.len()).expect("a dozen");
    let mut parameters = vec![("path_count", count)];
    for (knot, values) in knots.iter().enumerate() {
        let names = mask_path_parameter_names(knot).expect("a knot");
        parameters.extend(names.iter().copied().zip(*values));
    }
    path(&parameters)
}

fn masked(effects: Vec<Effect>) -> Clip {
    solid(2, ORANGE, BlendMode::Normal, effects)
}

fn seen(r: &mut FrameRenderer, effects: Vec<Effect>) -> Vec<u8> {
    let document = document(vec![plate(), masked(effects)]);
    coverage(r, &document, 1).expect("the mask is drawn")
}

fn pixels() -> impl Iterator<Item = [f64; 2]> {
    (0..H).flat_map(|y| {
        (0..W).map(move |x| {
            [
                (f64::from(x) + 0.5) / f64::from(W),
                (f64::from(y) + 0.5) / f64::from(H),
            ]
        })
    })
}

fn stored(mask: &Effect, name: &str, neutral: i32) -> f64 {
    let value = mask.static_integer_parameter(name);
    f64::from(value.map_or(neutral, |value| i32::try_from(value).expect("in range")))
}

fn outline(mask: &Effect) -> Vec<[f64; 2]> {
    let knots = mask_path(mask).expect("a path");
    let unit = |point: [i64; 2]| {
        point.map(|value| f64::from(i32::try_from(value).expect("in range")) / 10_000.0)
    };
    let mut points = Vec::new();
    for (knot, next) in knots.iter().zip(knots.iter().cycle().skip(1)) {
        let control = [knot.point, knot.handle_out, next.handle_in, next.point].map(unit);
        for step in 0..256 {
            let t = f64::from(step) / 256.0;
            let s = 1.0 - t;
            let weights = [s * s * s, 3.0 * s * s * t, 3.0 * s * t * t, t * t * t];
            points.push([0, 1].map(|axis| {
                (weights.iter().zip(&control))
                    .map(|(weight, point)| weight * point[axis])
                    .sum()
            }));
        }
    }
    points
}

fn measured(mask: &Effect, points: &[[f64; 2]], uv: [f64; 2]) -> (f64, f64) {
    let local = [
        (uv[0] - stored(mask, "center_x_percent", 50) / 100.0)
            / (stored(mask, "width_percent", 100) / 200.0),
        (uv[1] - stored(mask, "center_y_percent", 50) / 100.0)
            / (stored(mask, "height_percent", 100) / 200.0),
    ];
    let (mut inside, mut nearest) = (false, f64::MAX);
    for (a, b) in points.iter().zip(points.iter().cycle().skip(1)) {
        if (a[1] > local[1]) != (b[1] > local[1])
            && local[0] < a[0] + (b[0] - a[0]) * (local[1] - a[1]) / (b[1] - a[1])
        {
            inside = !inside;
        }
        let edge = [b[0] - a[0], b[1] - a[1]];
        let from = [local[0] - a[0], local[1] - a[1]];
        let length = edge[0] * edge[0] + edge[1] * edge[1];
        let along = if length > 0.0 {
            ((from[0] * edge[0] + from[1] * edge[1]) / length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        nearest = nearest.min((from[0] - edge[0] * along).hypot(from[1] - edge[1] * along));
    }
    let feather = stored(mask, "feather_percent", 0) / 200.0;
    let covered = match (inside, feather > 0.0) {
        (false, _) => 0.0,
        (true, false) => 1.0,
        (true, true) => {
            let t = (nearest / feather).clamp(0.0, 1.0);
            t * t * (3.0 - 2.0 * t)
        }
    };
    if stored(mask, "invert", 0) > 0.0 {
        (1.0 - covered, nearest)
    } else {
        (covered, nearest)
    }
}

#[test]
fn a_path_matches_the_reference_hard_soft_and_turned_round() {
    let Some(mut r) = renderer() else {
        return;
    };
    let grade = effect(
        2,
        "primary_correction",
        &[
            ("saturation_percent", 30),
            ("matte_enabled", 1),
            ("matte_window_count", 1),
        ],
    );
    for feather in [0, 30, 100] {
        for invert in [0, 1] {
            let mut parameters = WAVY.to_vec();
            parameters.extend([("feather_percent", feather), ("invert", invert)]);
            let mask = path(&parameters);
            let points = outline(&mask);
            let drawn = seen(&mut r, vec![grade.clone(), mask.clone()]);
            let mut shades = [0_usize; 3];
            for (index, (code, uv)) in drawn.iter().zip(pixels()).enumerate() {
                shades[usize::from(*code > 0) + usize::from(*code == 255)] += 1;
                let (expected, nearest) = measured(&mask, &points, uv);
                if feather == 0 && nearest < 2e-3 {
                    continue;
                }
                let off = (f64::from(*code) - 255.0 * expected).abs();
                assert!(
                    off <= 2.0,
                    "feather={feather} invert={invert} pixel {index}: {code}, {expected}"
                );
            }
            assert!(shades[0] > 500 && shades[2] > 500, "{shades:?}");
            assert_eq!(shades[1] == 0, feather == 0, "{shades:?}");
        }
    }
}

#[test]
fn an_untouched_path_looks_like_the_ellipse() {
    let Some(mut r) = renderer() else {
        return;
    };
    for feather in [0, 60] {
        for invert in [0, 1] {
            let shared = [
                ("center_x_percent", 40),
                ("width_percent", 62),
                ("height_percent", 74),
                ("feather_percent", feather),
                ("invert", invert),
            ];
            let mut ellipse = vec![("shape_token", 2)];
            ellipse.extend(shared);
            let round = seen(&mut r, vec![effect(1, "mask", &ellipse)]);
            let drawn = seen(&mut r, vec![path(&shared)]);
            let apart = (drawn.iter().zip(&round))
                .filter(|(a, b)| a.abs_diff(**b) > 2)
                .count();
            assert!(apart <= 4, "feather={feather} invert={invert}: {apart}");
        }
    }
}

#[test]
fn a_path_that_doubles_back_leaves_a_hole() {
    let Some(mut r) = renderer() else {
        return;
    };
    let [out, back] = [8_000, 3_000];
    let corners = [
        [-out, -out],
        [out, -out],
        [out, out],
        [-out, out],
        [-out, -out],
        [-back, -back],
        [back, -back],
        [back, back],
        [-back, back],
        [-back, -back],
    ];
    let straight = corners.map(|[x, y]| [x, y, x, y, x, y]);
    let drawn = seen(&mut r, vec![knotted(&straight)]);
    let at = |x: u32, y: u32| drawn[(y * W + x) as usize];
    assert_eq!(at(W / 2, H / 2), 0, "inside both squares");
    assert_eq!(at(W / 4, H / 2), 255, "between them");
    assert_eq!(at(W / 2, H / 4), 255, "between them, above");
    assert_eq!(at(4, H / 2), 0, "outside both");
}

#[test]
fn the_longest_path_with_the_widest_handles_still_draws() {
    let Some(mut r) = renderer() else {
        return;
    };
    let points = [
        [0, -9_000],
        [4_000, -7_000],
        [8_000, -5_000],
        [9_000, 0],
        [8_000, 5_000],
        [4_000, 7_000],
        [0, 9_000],
        [-4_000, 7_000],
        [-8_000, 5_000],
        [-9_000, 0],
        [-8_000, -5_000],
        [-4_000, -7_000],
    ];
    let loops = points.map(|[x, y]| {
        let far = |value: i64| (value * 6).clamp(-40_000, 40_000);
        [x, y, far(y), far(x), far(x), far(y)]
    });
    let mask = knotted(&loops);
    let outline = outline(&mask);
    let drawn = seen(&mut r, vec![mask.clone()]);
    for (index, (code, uv)) in drawn.iter().zip(pixels()).enumerate() {
        let (expected, nearest) = measured(&mask, &outline, uv);
        assert!(
            nearest < 4e-3 || (f64::from(*code) - 255.0 * expected).abs() <= 2.0,
            "pixel {index}: {code}, {expected}"
        );
    }
}

#[test]
fn path_keys_move_the_rendered_mask() {
    let Some(mut r) = renderer() else {
        return;
    };
    let moved = moving(path(&[]), "path1_x", 4_000, 20_000);
    let mut document = document(vec![plate(), masked(vec![moved])]);
    let halfway = coverage(&mut r, &document, 1).expect("the mask is drawn");
    assert_eq!(halfway, seen(&mut r, vec![path(&[("path1_x", 12_000)])]));
    assert_ne!(halfway, seen(&mut r, vec![path(&[])]));
    document.tracks[1].clips[0].effects[0].keyframes.clear();
    let still = coverage(&mut r, &document, 1).expect("the mask is drawn");
    assert_eq!(still, seen(&mut r, vec![path(&[])]));
}

#[test]
fn a_path_cuts_the_blurred_picture_where_it_was() {
    let Some(mut r) = renderer() else {
        return;
    };
    let mut parameters = WAVY.to_vec();
    parameters.extend([
        ("center_x_percent", 50),
        ("center_y_percent", 50),
        ("width_percent", 44),
        ("height_percent", 44),
    ]);
    let mask = path(&parameters);
    let base = document(vec![plate(), masked(vec![mask.clone()])]);
    let expected = working(&mut r, &base, 4);
    for edge in [0, 1] {
        let blur = effect(
            2,
            "gaussian_blur",
            &[("edge_token", edge), ("radius_basis_points", 800)],
        );
        let blurred = document(vec![plate(), masked(vec![mask.clone(), blur])]);
        let error = difference(&working(&mut r, &blurred, 4), &expected);
        assert!(
            error <= 0.003,
            "edge {edge} moved the path or blurred its edge by {error}"
        );
    }
}

#[test]
fn a_path_masked_frame_exports_as_it_previews() {
    let Some(mut r) = renderer() else {
        return;
    };
    let mut parameters = WAVY.to_vec();
    parameters.push(("feather_percent", 100));
    let mask = moving(path(&parameters), "path1_x", 2_000, 14_000);
    let below = solid(1, GREY, BlendMode::Normal, vec![]);
    let blue = solid(3, BLUE, BlendMode::Normal, vec![opacity(1, 30)]);
    let mut document = document(vec![below, masked(vec![mask]), blue]);
    document.fps = Rational::new(10, 1).expect("a frame rate");
    exports_as_it_previews(&mut r, &document, 0, 12);
}
