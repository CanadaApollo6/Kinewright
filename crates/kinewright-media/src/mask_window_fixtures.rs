//! Masks that hold several windows, against the CPU reference.
//!
//! The tolerances were set before the first run and are the ones track mattes
//! use: 1e-3 in linear light, two codes of 255 on the monitor, and one code of
//! 255 for a coverage view.

use kinewright_core::{
    AutomationCurve, BlendMode, Clip, ClipId, Document, Effect, EffectId, Keyframe,
    KeyframeInterpolation, MatteParams, ParamValue, TimeCode, mask_window_conversion, mask_windows,
};

use crate::{
    color_pipeline::Matte,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{
        BLUE, GREY, H, ORANGE, W, adjustment, assert_r27, document, effect, matched, opacity, px,
        solid, with_transition, working as linear,
    },
    mo3_fixtures::{ONE_STEP, difference, grouped, working},
    mo5_fixtures::{exports_as_it_previews, moving, plate},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
};

fn renderer() -> Option<FrameRenderer> {
    fixture_gpu_or_skip().map(FrameRenderer::legacy_fixture)
}

/// Four windows that overlap in places: a turned soft rectangle, a hard
/// ellipse, a turned ellipse left out of its own shape, and a sliver.
const WINDOWS: [(&str, i64); 26] = [
    ("window0_center_x_basis_points", 3_500),
    ("window0_center_y_basis_points", 4_500),
    ("window0_half_width_basis_points", 2_200),
    ("window0_half_height_basis_points", 2_600),
    ("window0_rotation_centidegrees", 2_750),
    ("window0_feather_basis_points", 3_000),
    ("window1_shape_token", 2),
    ("window1_center_x_basis_points", 6_300),
    ("window1_center_y_basis_points", 5_000),
    ("window1_half_width_basis_points", 2_000),
    ("window1_half_height_basis_points", 3_900),
    ("window2_shape_token", 2),
    ("window2_center_x_basis_points", 5_200),
    ("window2_center_y_basis_points", 5_100),
    ("window2_half_width_basis_points", 3_000),
    ("window2_half_height_basis_points", 1_300),
    ("window2_rotation_centidegrees", -6_120),
    ("window2_feather_basis_points", 10_000),
    ("window2_invert", 1),
    ("window3_center_x_basis_points", -800),
    ("window3_center_y_basis_points", 9_000),
    ("window3_half_width_basis_points", 9_000),
    ("window3_half_height_basis_points", 400),
    ("window3_rotation_centidegrees", 17_000),
    ("window3_feather_basis_points", 700),
    ("width_percent", 1),
];

fn mask(id: u64, count: i64, more: &[(&str, i64)]) -> Effect {
    let mut parameters = WINDOWS.to_vec();
    parameters.push(("window_count", count));
    parameters.extend(more);
    effect(id, "mask", &parameters)
}

fn masked(effects: Vec<Effect>) -> Clip {
    solid(2, ORANGE, BlendMode::Normal, effects)
}

/// Every count, join and direction, through soft edges and turns.
#[test]
fn mask_windows_look_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    for count in 1..=4 {
        for combine in [0, 1] {
            for invert in [0, 1] {
                let label = format!("{count} windows combine={combine} invert={invert}");
                let more = [("combine_token", combine), ("invert", invert)];
                let clips = vec![plate(), masked(vec![mask(1, count, &more)])];
                matched(&mut r, &document(clips), 4, &label);
            }
        }
    }
    // Two rectangles side by side: union has both, intersection neither, and
    // one of them turned inside out leaves the other alone.
    let side = |more: &[(&str, i64)]| {
        let mut parameters = vec![
            ("window_count", 2),
            ("window0_center_x_basis_points", 2_500),
            ("window1_center_x_basis_points", 7_500),
            ("window0_half_width_basis_points", 1_500),
            ("window1_half_width_basis_points", 1_500),
        ];
        parameters.extend(more);
        document(vec![plate(), masked(vec![effect(1, "mask", &parameters)])])
    };
    let [left, right] = [W / 4, W * 3 / 4];
    let intersect = ("combine_token", 1);
    for (label, more, shown) in [
        ("both", vec![], [true, true]),
        ("neither", vec![intersect], [false, false]),
        (
            "without the right one",
            vec![intersect, ("window1_invert", 1)],
            [true, false],
        ),
        ("turned round", vec![("invert", 1)], [false, false]),
    ] {
        let image = matched(&mut r, &side(&more), 4, label);
        for (x, shown) in [left, right].into_iter().zip(shown) {
            let expected = linear(if shown { ORANGE } else { GREY });
            assert_r27(&px(&image, x, H / 2), &expected, label);
        }
    }
}

/// Keys move every value, and the mask works under opacity, blend modes,
/// transforms and transitions, and inside a composite shot.
#[test]
fn mask_windows_move_blend_and_group_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    let mut travelling = mask(1, 3, &[]);
    for (name, from, to) in [
        ("window0_center_x_basis_points", 1_000, 8_000),
        ("window0_rotation_centidegrees", -9_000, 9_000),
        ("window0_feather_basis_points", 0, 9_000),
        ("window1_half_width_basis_points", 500, 4_000),
        ("window1_half_height_basis_points", 4_000, 300),
        ("window2_center_y_basis_points", -2_000, 12_000),
    ] {
        travelling = moving(travelling, name, from, to);
    }
    let place = effect(
        2,
        "transform",
        &[
            ("scale_percent", 80),
            ("scale_x_percent", 125),
            ("rotation_centidegrees", 1_500),
            ("x_percent", 6),
        ],
    );
    let effects = vec![travelling, place, opacity(3, 70)];
    for blend in [BlendMode::Normal, BlendMode::Screen] {
        for transition in [None, Some("wipe_left"), Some("crossfade")] {
            let mut clip = masked(effects.clone());
            clip.blend_mode = blend;
            if let Some(name) = transition {
                clip = with_transition(clip, name, 7);
            }
            let flat = document(vec![plate(), clip]);
            for at in [0, 3, 8] {
                let label = format!("{blend:?} {transition:?} at {at}");
                let expected = matched(&mut r, &flat, at, &label);
                if blend == BlendMode::Normal && transition.is_none() {
                    let shot = working(&mut r, &grouped(&flat, 1, &[1, 2]), at);
                    let worst = difference(&shot, &expected);
                    assert!(worst <= 2.0 * ONE_STEP, "{label} in a shot: {worst}");
                }
            }
        }
    }
}

/// A mask turned into windows by the edits the viewer makes looks the same,
/// and a mask of one shape renders to the bit whatever its unused windows say.
#[test]
fn a_single_shape_keeps_its_look_as_a_window() {
    let Some(mut r) = renderer() else {
        return;
    };
    for shape in [1, 2] {
        for feather in [0, 1, 40, 100] {
            for invert in [0, 1] {
                let label = format!("shape={shape} feather={feather} invert={invert}");
                let single = effect(
                    1,
                    "mask",
                    &[
                        ("shape_token", shape),
                        ("center_x_percent", 42),
                        ("width_percent", 61),
                        ("height_percent", 77),
                        ("feather_percent", feather),
                        ("invert", invert),
                    ],
                );
                let mut document = document(vec![plate(), masked(vec![single.clone()])]);
                let before = matched(&mut r, &document, 4, &label);
                let mut unused = document.clone();
                for (name, value) in WINDOWS.iter().filter(|(name, _)| name.starts_with("win")) {
                    unused.tracks[1].clips[0].effects[0]
                        .parameters
                        .insert((*name).to_owned(), ParamValue::Integer(*value));
                }
                assert_eq!(working(&mut r, &unused, 4), before, "{label}");
                for operation in mask_window_conversion(ClipId(2), &single, TimeCode(10)) {
                    operation.apply(&mut document).expect("the edit applies");
                }
                let after = matched(&mut r, &document, 4, &label);
                let worst = difference(&after, &before);
                println!("MASK_CONVERSION {label};worst={worst:e}");
                // A window stores its edge in hundredths of a percent of the
                // picture, so the ramp may start and end that much aside. The
                // steepest part of a ramp this wide turns that into:
                let band = f32::from(u8::try_from(feather).unwrap()) / 100.0 * 0.61 / 4.0;
                let aside = if feather == 0 { 0.0 } else { 1.5 * 1e-4 / band };
                assert!(worst <= 2e-3 + aside, "{label}: {worst}, not {aside}");
            }
        }
    }
}

/// The picture stays the same over the whole clip while the size and the
/// feather move by keys at different frames with different easing.
#[test]
fn a_moving_shape_keeps_its_look_as_a_window() {
    let Some(mut r) = renderer() else {
        return;
    };
    let curve = |values: &[(i64, i64)], interpolation| AutomationCurve {
        keyframes: (values.iter())
            .map(|&(at, value)| Keyframe {
                at: TimeCode(at),
                value,
                interpolation,
                tangent_in: 0,
                tangent_out: 0,
            })
            .collect(),
        motion: None,
    };
    let (still, soft) = (
        KeyframeInterpolation::Linear,
        KeyframeInterpolation::EaseInOut,
    );
    for shape in [1, 2] {
        for (label, width, height) in [
            ("standing", vec![(0, 80), (8, 80)], vec![(0, 60), (8, 60)]),
            (
                "moving",
                vec![(0, 40), (5, 90), (8, 70)],
                vec![(1, 90), (6, 40)],
            ),
        ] {
            let mut single = effect(1, "mask", &[("shape_token", shape)]);
            for (name, curve) in [
                ("width_percent", curve(&width, soft)),
                ("height_percent", curve(&height, still)),
                (
                    "feather_percent",
                    curve(&[(0, 40), (3, 100), (8, 50)], still),
                ),
            ] {
                single.keyframes.insert(name.to_owned(), curve);
            }
            let before = document(vec![plate(), masked(vec![single.clone()])]);
            let mut after = before.clone();
            for operation in mask_window_conversion(ClipId(2), &single, TimeCode(9)) {
                operation.apply(&mut after).expect("the edit applies");
            }
            let worst = (0..9)
                .map(|at| {
                    let (now, then) = (working(&mut r, &after, at), working(&mut r, &before, at));
                    difference(&now, &then)
                })
                .fold(0.0, f32::max);
            println!("MASK_CONVERSION {label} shape={shape} worst={worst:e}");
            // The single shape draws whole percents, so its edge is up to half
            // a percent from where its keys put it, on ramps this wide.
            assert!(worst <= 0.05, "{label} shape={shape}: {worst}");
        }
    }
}

pub(crate) fn coverage(
    r: &mut FrameRenderer,
    document: &Document,
    effect: u64,
) -> Result<Vec<u8>, String> {
    let (scale, strategy) = (RenderScale::FullResolution, DecodeStrategy::Seek);
    r.render_matte(
        document,
        TimeCode(4),
        document.resolution,
        scale,
        strategy,
        ClipId(2),
        EffectId(effect),
    )
    .map(|view| view.coverage)
    .map_err(|error| error.to_string())
}

/// The mask on its own is what the picture was multiplied by, whatever else
/// the clip carries, and only the mask that is drawn can be shown.
#[test]
#[allow(clippy::cast_precision_loss)]
fn the_mask_view_shows_the_mask_the_clip_is_drawn_with() {
    let Some(mut r) = renderer() else {
        return;
    };
    let shown = mask(2, 3, &[("invert", 1)]);
    let first = effect(1, "mask", &[]);
    let key = effect(3, "chroma_key", &[]);
    let edges = effect(4, "crop", &[("left_percent", 20)]);
    let clip = masked(vec![first, shown.clone(), key, edges, opacity(5, 20)]);
    let document = document(vec![plate(), clip]);
    let params: MatteParams = mask_windows(&shown).expect("windows");
    let reference = Matte::from_params(&params).expect("a mask");
    let seen = coverage(&mut r, &document, 2).expect("the mask is drawn");
    for (index, code) in seen.iter().enumerate() {
        let (x, y) = (index % W as usize, index / W as usize);
        let uv = [(x as f32 + 0.5) / W as f32, (y as f32 + 0.5) / H as f32];
        let expected = 255.0 * reference.coverage(uv, W as f32 / H as f32, [0.0; 3]);
        assert!((f32::from(*code) - expected).abs() <= 1.0, "{x},{y}");
    }
    let refused = coverage(&mut r, &document, 1).expect_err("a later mask replaces it");
    assert!(refused.contains("replaced_by_a_later_one"), "{refused}");
}

/// Where an adjustment does not reach, its mask and its colour matte keep
/// nothing, and the picture below it is not taken for coverage.
#[test]
fn the_view_of_an_adjustment_shows_nothing_of_the_picture_below() {
    let Some(mut r) = renderer() else {
        return;
    };
    let half = effect(1, "transform", &[("scale_percent", 50)]);
    let below = solid(1, [255, 255, 255], BlendMode::Normal, vec![]);
    let matte = [
        ("saturation_percent", 30),
        ("matte_enabled", 1),
        ("matte_window_count", 1),
    ];
    for (name, parameters) in [("mask", &[][..]), ("primary_correction", &matte)] {
        let shown = effect(2, name, parameters);
        let clip = adjustment(2, BlendMode::Normal, vec![half.clone(), shown]);
        let seen = coverage(&mut r, &document(vec![below.clone(), clip]), 2);
        let seen = seen.expect("a view");
        assert_eq!(seen[0], 0, "{name} outside the adjustment");
        assert_eq!(seen[seen.len() / 2 + W as usize / 2], 255, "{name}");
    }
}

/// What is previewed is what is exported, through an encoder and back. The
/// edges are soft: across a hard one the encoder keeps colour at half size.
#[test]
fn a_masked_frame_exports_as_it_previews() {
    let Some(mut r) = renderer() else {
        return;
    };
    let soft = [0, 1, 2].map(|window| format!("window{window}_feather_basis_points"));
    let soft: Vec<_> = soft.iter().map(|name| (name.as_str(), 9_000)).collect();
    let mask = moving(
        mask(1, 3, &soft),
        "window1_center_x_basis_points",
        2_000,
        8_000,
    );
    let below = solid(1, GREY, BlendMode::Normal, vec![]);
    let blue = solid(3, BLUE, BlendMode::Normal, vec![opacity(1, 30)]);
    let mut document = document(vec![below, masked(vec![mask]), blue]);
    document.fps = kinewright_core::Rational::new(10, 1).expect("a frame rate");
    exports_as_it_previews(&mut r, &document, 0, 12);
}

/// The edge of a window cuts an already softened solid. Applying the mask
/// before the blur would soften the window itself. The padding needed for a
/// fading blur must not move either window.
#[test]
fn windows_cut_the_blurred_picture_in_their_original_positions() {
    let Some(mut r) = renderer() else {
        return;
    };
    let windows = effect(
        1,
        "mask",
        &[
            ("window_count", 2),
            ("window0_center_x_basis_points", 3200),
            ("window0_half_width_basis_points", 950),
            ("window0_half_height_basis_points", 1600),
            ("window0_rotation_centidegrees", 2300),
            ("window1_center_x_basis_points", 6800),
            ("window1_half_width_basis_points", 1400),
            ("window1_half_height_basis_points", 1800),
            ("window1_shape_token", 2),
            ("window1_feather_basis_points", 2500),
        ],
    );
    let base = document(vec![plate(), masked(vec![windows.clone()])]);
    let expected = matched(&mut r, &base, 4, "two windows without blur");
    for edge in [0, 1] {
        let blur = effect(
            2,
            "gaussian_blur",
            &[("edge_token", edge), ("radius_basis_points", 800)],
        );
        let blurred = document(vec![plate(), masked(vec![windows.clone(), blur])]);
        let error = difference(&working(&mut r, &blurred, 4), &expected);
        assert!(
            error <= 0.003,
            "edge {edge} moved a window or blurred its edge by {error}"
        );
    }
}
