use kinewright_core::{
    BlendMode, Clip, Effect, MASK_MOTION_IDENTITY, MASK_MOTION_NAMES, ParamValue, Rational,
    TimeCode, mask_path, mask_path_parameter_names,
};

use crate::{
    compositor::params_for_at,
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

const MOTIONS: [[i64; 8]; 4] = [
    [123_456, -78_901, 40_625, 0, 0, 81_250, 0, 0],
    [50_000, 0, 54_127, -17_188, 56_818, 54_127, 0, 0],
    [
        -40_000, 30_000, 56_250, 6_250, -3_125, 68_750, 56_250, -37_500,
    ],
    [20_000, 0, -62_500, 0, 0, 62_500, 31_250, 0],
];

fn shaped(token: i64, more: &[(&str, i64)]) -> Effect {
    let mut parameters = vec![
        ("shape_token", token),
        ("center_x_percent", 45),
        ("center_y_percent", 55),
        ("width_percent", 50),
        ("height_percent", 60),
    ];
    if token == 3 {
        parameters = vec![("shape_token", token)];
        parameters.extend(WAVY);
    }
    parameters.extend_from_slice(more);
    effect(1, "mask", &parameters)
}

fn motion(values: [i64; 8]) -> Vec<(&'static str, i64)> {
    MASK_MOTION_NAMES.into_iter().zip(values).collect()
}

fn edge(mask: &Effect) -> Vec<[f64; 2]> {
    let half = [
        stored(mask, "width_percent", 100) / 200.0,
        stored(mask, "height_percent", 100) / 200.0,
    ];
    let local = match mask.static_integer_parameter("shape_token") {
        Some(3) => outline(mask),
        Some(2) => (0..2048)
            .map(|step| {
                let turn = f64::from(step) / 2048.0 * std::f64::consts::TAU;
                [turn.cos(), turn.sin()]
            })
            .collect(),
        _ => vec![[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]],
    };
    let stored_motion = kinewright_core::mask_motion(mask);
    let [tx, ty, xx, xy, yx, yy, px, py] = std::array::from_fn(|i| {
        f64::from(i32::try_from(stored_motion[i]).expect("in range"))
            / if i < 2 { 1e6 } else { 62_500.0 }
    });
    local
        .into_iter()
        .map(|point| {
            let [x, y] = [point[0] * half[0], point[1] * half[1]];
            let depth = 1.0 + px * x + py * y;
            assert!(depth > 0.0);
            [
                stored(mask, "center_x_percent", 50) / 100.0 + tx + (xx * x + xy * y) / depth,
                stored(mask, "center_y_percent", 50) / 100.0 + ty + (yx * x + yy * y) / depth,
            ]
        })
        .collect()
}

fn within(polygon: &[[f64; 2]], at: [f64; 2]) -> (bool, f64) {
    let (mut inside, mut nearest) = (false, f64::MAX);
    for (a, b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
        if (a[1] > at[1]) != (b[1] > at[1])
            && at[0] < a[0] + (b[0] - a[0]) * (at[1] - a[1]) / (b[1] - a[1])
        {
            inside = !inside;
        }
        let along = [b[0] - a[0], b[1] - a[1]];
        let from = [at[0] - a[0], at[1] - a[1]];
        let length = along[0] * along[0] + along[1] * along[1];
        let share = if length > 0.0 {
            ((from[0] * along[0] + from[1] * along[1]) / length).clamp(0.0, 1.0)
        } else {
            0.0
        };
        nearest = nearest.min((from[0] - along[0] * share).hypot(from[1] - along[1] * share));
    }
    (inside, nearest)
}

#[test]
fn tracked_motion_draws_where_the_forward_map_puts_each_shape() {
    let Some(mut r) = renderer() else {
        return;
    };
    for token in [1, 2, 3] {
        for (case, values) in MOTIONS.into_iter().enumerate() {
            let mut parameters = motion(values);
            let mask = shaped(token, &parameters);
            let moved = edge(&mask);
            let drawn = seen(&mut r, vec![mask]);
            parameters.push(("invert", 1));
            let turned = seen(&mut r, vec![shaped(token, &parameters)]);
            let (mut covered, mut checked) = (0, 0);
            for (index, uv) in pixels().enumerate() {
                let (inside, nearest) = within(&moved, uv);
                if nearest < 2e-3 {
                    continue;
                }
                let code = if inside { 255 } else { 0 };
                assert_eq!(drawn[index], code, "shape {token} motion {case} at {uv:?}");
                assert_eq!(turned[index], 255 - code, "shape {token} motion {case}");
                covered += usize::from(inside);
                checked += 1;
            }
            assert!(covered > 500 && checked > 12_000, "{covered} of {checked}");
        }
    }
}

#[test]
fn tracked_motion_places_an_edge_within_a_pixel() {
    let Some(mut r) = renderer() else {
        return;
    };
    let row = (H / 2 * W) as usize;
    for (shift, left, right) in [(2_500, 255, 0), (3_750, 0, 255)] {
        let mask = effect(1, "mask", &[("width_percent", 50), ("mask_tx", shift)]);
        let drawn = seen(&mut r, vec![mask]);
        assert_eq!(
            (drawn[row + 40], drawn[row + 120]),
            (left, right),
            "{shift}"
        );
    }
}

#[test]
fn a_soft_edge_travels_with_its_plane() {
    let Some(mut r) = renderer() else {
        return;
    };
    for token in [1, 2, 3] {
        let soft = [("feather_percent", 70)];
        let mut halved = soft.to_vec();
        halved.extend([("mask_xx", 31_250), ("mask_yy", 31_250)]);
        halved.extend([("mask_tx", 250_000)]);
        let moved = seen(&mut r, vec![shaped(token, &halved)]);
        let mut posed = shaped(token, &soft);
        for name in ["width_percent", "height_percent"] {
            let size = posed.static_integer_parameter(name).expect("stored");
            posed
                .parameters
                .insert(name.into(), ParamValue::Integer(size / 2));
        }
        let centre = posed.static_integer_parameter("center_x_percent");
        posed.parameters.insert(
            "center_x_percent".into(),
            ParamValue::Integer(centre.expect("stored") + 25),
        );
        let placed = seen(&mut r, vec![posed]);
        assert!(moved.iter().any(|code| (1..255).contains(code)));
        let apart = moved.iter().zip(&placed).map(|(a, b)| a.abs_diff(*b)).max();
        assert!(apart <= Some(1), "shape {token}: {apart:?}");
    }
}

#[test]
fn a_flattened_mask_covers_nothing_and_turned_round_everything() {
    let Some(mut r) = renderer() else {
        return;
    };
    for token in [1, 2, 3] {
        for flat in [
            [0, 0, 62_500, 125_000, 31_250, 62_500, 0, 0],
            [0, 0, 0, 0, 0, 0, 56_250, 0],
        ] {
            for (invert, code) in [(0, 0), (1, 255)] {
                let mut parameters = motion(flat);
                parameters.push(("invert", invert));
                let drawn = seen(&mut r, vec![shaped(token, &parameters)]);
                assert!(drawn.iter().all(|seen| *seen == code), "{token} {flat:?}");
            }
        }
    }
}

#[test]
fn nothing_behind_the_camera_comes_back_into_view() {
    let Some(mut r) = renderer() else {
        return;
    };
    for (invert, ahead, beyond) in [(0, 255, 0), (1, 0, 255)] {
        let mask = effect(1, "mask", &[("mask_px", 500_000), ("invert", invert)]);
        let drawn = seen(&mut r, vec![mask]);
        for (code, [u, v]) in drawn.iter().zip(pixels()) {
            if u < 0.49 {
                assert_eq!(*code, ahead, "{u} {v}");
            } else if u > 0.61 {
                assert_eq!(*code, beyond, "{u} {v}");
            }
        }
    }
}

#[test]
fn stored_identity_changes_nothing() {
    let Some(mut r) = renderer() else {
        return;
    };
    for token in [1, 2, 3] {
        let soft = [("feather_percent", 40)];
        let mut same = soft.to_vec();
        same.extend(motion(MASK_MOTION_IDENTITY));
        assert_eq!(
            seen(&mut r, vec![shaped(token, &soft)]),
            seen(&mut r, vec![shaped(token, &same)])
        );
    }
}

#[test]
fn motion_keys_move_the_rendered_mask_and_its_timing_estimate_gives_way() {
    let Some(mut r) = renderer() else {
        return;
    };
    let moved = moving(shaped(1, &[]), "mask_tx", 0, 200_000);
    let halfway = seen(&mut r, vec![moved.clone()]);
    assert_eq!(
        halfway,
        seen(&mut r, vec![shaped(1, &[("mask_tx", 100_000)])])
    );
    assert_ne!(halfway, seen(&mut r, vec![shaped(1, &[])]));
    let area = |frame| {
        let effects = [moved.clone()];
        let at = Some(TimeCode(frame));
        params_for_at(
            &effects,
            crate::timeline::TransitionRenderParams::default(),
            at,
        )
        .mask_area_for_timing(&effects, at)
    };
    assert!(area(0) < 0.5);
    assert!((area(8) - 1.0).abs() < f32::EPSILON);
}

#[test]
fn a_moved_mask_cuts_the_blurred_picture_where_it_was() {
    let Some(mut r) = renderer() else {
        return;
    };
    for token in [1, 2, 3] {
        let mut parameters = vec![("width_percent", 44), ("height_percent", 44)];
        parameters.extend(motion([
            30_000, -20_000, 56_250, 9_375, -6_250, 59_375, 31_250, -18_750,
        ]));
        let mut mask = shaped(token, &[]);
        for (name, value) in parameters {
            mask.parameters
                .insert(name.into(), ParamValue::Integer(value));
        }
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
            assert!(error <= 0.003, "shape {token} edge {edge}: {error}");
        }
    }
}

#[test]
fn a_moving_mask_exports_as_it_previews() {
    let Some(mut r) = renderer() else {
        return;
    };
    for token in [1, 3] {
        let parameters = [("feather_percent", 100), ("mask_px", 43_750)];
        let mask = moving(shaped(token, &parameters), "mask_tx", -150_000, 150_000);
        let below = solid(1, GREY, BlendMode::Normal, vec![]);
        let blue = solid(3, BLUE, BlendMode::Normal, vec![opacity(1, 30)]);
        let mut document = document(vec![below, masked(vec![mask]), blue]);
        document.fps = Rational::new(10, 1).expect("a frame rate");
        exports_as_it_previews(&mut r, &document, 0, 12);
    }
}
