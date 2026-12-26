//! The ends of the ranges: pictures as wide as a texture can be, narrow masks,
//! many effects, and no effect at all.

use kinewright_core::{BlendMode, Effect, MatteChannel};

use super::{
    BELOW, Values, badge, blur, close, compositor, effect, frame, glow, layer,
    layers::{Layer, drawn, flat, seen, sized},
    matches, picture_twin, plate, render, shadow,
};
use crate::{
    compositor::{Compositor, LayerRole},
    gpu_test_support::fixture_gpu_or_skip,
    mo3_fixtures::{ONE_STEP, difference},
};

fn transform(values: Values) -> Effect {
    effect(1, "transform", values)
}

/// The widest frame there is has no texel to spare for what an effect needs
/// around its picture. Its right end looks like the reference all the same.
#[test]
fn the_widest_frame_keeps_its_ends() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (8_192, 16);
    let bars = |[x, y]: [i64; 2]| {
        if !(0..8_192).contains(&x) || !(0..16).contains(&y) {
            return [0.0; 4];
        }
        let near = (x / 5) % 3 == 0 || x > 8_180;
        let there = f64::from(u8::from(near && y > 3));
        [0.9 * there, 0.3 * there, 0.1 * there, there]
    };
    let halos = [
        glow(&[("threshold_percent", 0), ("radius_basis_points", 2_500)]),
        shadow(&[
            ("distance_basis_points", 2_500),
            ("softness_basis_points", 2_000),
        ]),
    ];
    let soft = [blur(&[("radius_basis_points", 2_500)])];
    let faded = [blur(&[("radius_basis_points", 2_500), ("edge_token", 1)])];
    for (label, stack) in [("halos", &halos[..]), ("blur", &soft), ("fade", &faded)] {
        let around = picture_twin::reach(stack, 16);
        let own = picture_twin::Picture::new([8_192, 16], around, bars);
        let expected = picture_twin::over(&picture_twin::layer(&own, stack), stack, BELOW);
        let layers = [
            Layer::picture(&flat(size, BELOW), vec![]),
            Layer::picture(&sized(size, bars), stack.to_vec()),
        ];
        close(&drawn(&compositor, size, &layers), &expected, label);
    }
}

/// An enlarged layer is blurred at more than the frame's size, but never so
/// large that its soft edge has no room.
#[test]
fn a_wide_source_fades_on_both_sides() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (3_840, 16);
    // Ten thousand pixels wide, one end of it a quarter into the frame.
    let below = |x: f64| {
        let steps = (0..4_000).map(|step| x - 0.01 * (f64::from(step) + 0.5));
        steps.map(|x| (-0.5 * x * x).exp()).sum::<f64>() * 0.01 / std::f64::consts::TAU.sqrt()
    };
    // Two pixels at the source's own size, and enlarged with it.
    let deviation = 5.0;
    for side in [1, -1] {
        let stack = vec![
            blur(&[("radius_basis_points", 2_500), ("edge_token", 1)]),
            transform(&[("scale_percent", 250), ("x_percent", 100 * side)]),
        ];
        let layers = [
            Layer::picture(&flat(size, [0.0; 3]), vec![]),
            Layer::picture(&flat((8_192, 34), [0.8; 3]), stack),
        ];
        let image = drawn(&compositor, size, &layers);
        for along in 920..1_000_u32 {
            let x = if side > 0 { along } else { 3_839 - along };
            let shown = image.pixels[((8 * 3_840 + x) * 4) as usize];
            let expected = 0.8 * below((f64::from(along) + 0.5 - 960.0) / deviation);
            assert!(
                (f64::from(shown) - expected).abs() <= f64::from(super::TOLERANCE),
                "{along} from side {side}: {shown} instead of {expected}"
            );
        }
    }
}

/// Every effect of a layer shares the same few pictures.
#[test]
fn more_effects_take_no_more_memory() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let below = frame(plate);
    let own = frame(badge);
    let peak = |count: usize| {
        let gpu = gpu.test_ledger_view();
        let compositor = Compositor::new(gpu.clone());
        let mut stack = Vec::new();
        for _ in 0..count {
            stack.push(glow(&[("radius_basis_points", 1_000)]));
            stack.push(shadow(&[("softness_basis_points", 1_000)]));
        }
        let _ = render(&compositor, &below, layer(&own, &stack, LayerRole::Pixels));
        gpu.ledger().peak_bytes()
    };
    let (few, many) = (peak(1), peak(8));
    println!("PICTURE_MEMORY two effects {few}, sixteen {many}");
    // The numbers of each pass are its own, and they are small.
    assert!(many < few + 64 * 1024, "{many} bytes instead of {few}");
}

/// A mask may be a hundredth of the layer, whose soft edge makes the picture
/// it is measured in larger.
#[test]
fn a_narrow_mask_keeps_its_width() {
    let Some(compositor) = compositor() else {
        return;
    };
    let narrow = |shape| {
        effect(
            3,
            "mask",
            &[
                ("shape_token", shape),
                ("width_percent", 1),
                ("height_percent", 70),
            ],
        )
    };
    let wide = || blur(&[("radius_basis_points", 2_500), ("edge_token", 1)]);
    let cast = || shadow(&[("distance_basis_points", 900)]);
    matches(&compositor, plate, &[wide(), narrow(1)], "a narrow mask");
    matches(
        &compositor,
        plate,
        &[wide(), cast(), narrow(1)],
        "a narrow mask and its shadow",
    );
}

/// An inverted matte hides nothing outside itself, and the frame's edge is not
/// where a layer ends: what lies past it still casts into the frame.
#[test]
fn an_inverted_matte_does_not_cut_a_shadow_from_outside() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (192, 108);
    let cast = || {
        vec![
            transform(&[("x_percent", 100)]),
            shadow(&[
                ("distance_basis_points", 2_500),
                ("angle_centidegrees", -9_000),
                ("opacity_percent", 100),
            ]),
        ]
    };
    let solid = |effects| Layer::picture(&flat(size, [0.6, 0.3, 0.1]), effects);
    let middle = || {
        let small = transform(&[("scale_percent", 30)]);
        Layer::picture(&flat(size, [1.0; 3]), vec![small])
    };
    let ground = || Layer::picture(&flat(size, BELOW), vec![]);
    let free = drawn(&compositor, size, &[ground(), solid(cast())]);
    assert!(
        free.pixels[(50 * 192 + 180) * 4] < 0.01,
        "there is a shadow"
    );
    for channel in MatteChannel::ALL {
        for matte in [Some(middle()), None] {
            let label = format!("{channel:?}, anything there {}", matte.is_some());
            let shaped = solid(cast()).matte(channel, true, matte);
            let image = drawn(&compositor, size, &[ground(), shaped]);
            assert!(difference(&image, &free) <= ONE_STEP, "{label}");
        }
        // Not inverted, it leaves nothing outside the frame.
        let shaped = solid(cast()).matte(channel, false, Some(middle()));
        let image = drawn(&compositor, size, &[ground(), shaped]);
        let bare = drawn(&compositor, size, &[ground()]);
        assert_eq!(image, bare);
    }
}

/// An inverted matte that reaches the frame's edge says nothing about what
/// lies past it, so there the layer is whole.
#[test]
fn a_matte_ends_where_the_frame_does() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (192, 108);
    let stack = || {
        vec![
            transform(&[("scale_percent", 150)]),
            shadow(&[
                ("distance_basis_points", 2_000),
                ("angle_centidegrees", 9_000),
                ("softness_basis_points", 0),
                ("opacity_percent", 100),
            ]),
        ]
    };
    let solid = |effects| Layer::picture(&flat(size, [0.6, 0.3, 0.1]), effects);
    let whole = || Layer::picture(&flat(size, [1.0; 3]), vec![]);
    let ground = Layer::picture(&flat(size, BELOW), vec![]);
    let shaped = solid(stack()).matte(MatteChannel::Alpha, true, Some(whole()));
    let image = drawn(&compositor, size, &[ground, shaped]);
    // Hidden everywhere in the frame, and whole to the left of it, from where
    // its shadow falls a fifth of the height into the frame.
    let red = |x: usize| image.pixels[(50 * 192 + x) * 4];
    assert!(red(20) < ONE_STEP, "the shadow: {}", red(20));
    assert!(
        (red(23) - 0.18).abs() < 2.0 * ONE_STEP,
        "past it: {}",
        red(23)
    );
}

/// Each filter is made when a layer first needs it.
#[test]
fn a_filter_is_made_when_it_is_needed() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let below = frame(plate);
    let own = frame(badge);
    let made = |stack: &[Effect]| {
        let compositor = Compositor::new(gpu.clone());
        let _ = render(&compositor, &below, layer(&own, stack, LayerRole::Pixels));
        compositor.picture_effect_pipelines()
    };
    assert_eq!(made(&[]), [""; 0]);
    let small = blur(&[("radius_basis_points", 50)]);
    assert_eq!(made(&[small]), ["gauss", "spread"]);
    let large = blur(&[("radius_basis_points", 2_000)]);
    assert_eq!(made(&[large]), ["shrink", "gauss", "spread"]);
    let light = glow(&[("radius_basis_points", 50)]);
    assert_eq!(made(&[light]), ["gauss", "bright", "glow"]);
    let dark = shadow(&[("softness_basis_points", 50)]);
    assert_eq!(made(&[dark]), ["gauss", "shadow"]);
}

/// The light of a layer in another blend mode, near the frame's own limit of
/// one texel.
#[test]
fn a_frame_of_one_pixel_is_drawn() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (1, 1);
    let stack = || {
        vec![
            blur(&[("edge_token", 1), ("radius_basis_points", 2_500)]),
            glow(&[("threshold_percent", 0), ("radius_basis_points", 2_500)]),
            shadow(&[("distance_basis_points", 2_500)]),
        ]
    };
    for mode in BlendMode::ALL {
        let own = || Layer::picture(&flat(size, [0.3; 3]), stack()).blend(mode);
        let picture = seen(&compositor, size, own, 0);
        assert!(picture.at([0, 0]).iter().all(|value| value.is_finite()));
    }
}

#[test]
fn a_fading_edge_stays_clear_when_only_the_height_is_halved() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (8_192, 64);
    let blur = |edge| {
        blur(&[
            ("radius_basis_points", 2_000),
            ("horizontal_percent", 50),
            ("edge_token", edge),
        ])
    };
    let plate = flat(size, [0.8; 3]);
    let black = flat(size, [0.0; 3]);
    for edge in [0, 1] {
        let layers = [
            Layer::picture(&black, vec![]),
            Layer::picture(&plate, vec![blur(edge)]),
        ];
        let frame = drawn(&compositor, size, &layers);
        let red = |x: usize| frame.pixels[4 * (32 * 8192 + x)];
        assert!((red(4096) - 0.8).abs() < super::TOLERANCE);
        for x in [0, 8191] {
            // At the centre of the first texel, half the Gaussian plus
            // half its middle weight is on the opaque side of the edge.
            let expected = if edge == 1 { 0.45 } else { 0.8 };
            assert!(
                (red(x) - expected).abs() < 0.01,
                "edge {edge} at {x}: {} for {expected}",
                red(x)
            );
        }
    }
}

#[test]
fn a_tall_source_keeps_at_least_one_column_for_blur() {
    let Some(compositor) = compositor() else {
        return;
    };
    let source = flat((1, 8_100), [0.8; 3]);
    let layer = Layer::picture(
        &source,
        vec![
            transform(&[("scale_percent", 50)]),
            blur(&[("radius_basis_points", 2_500), ("edge_token", 1)]),
        ],
    );
    let picture = drawn(&compositor, (32, 64), &[layer]);
    assert_eq!((picture.width, picture.height), (32, 64));
    assert!(picture.pixels.iter().all(|value| value.is_finite()));
}

#[test]
fn a_fractional_shadow_keeps_both_edge_columns_at_the_texture_limit() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (8_192, 64);
    let ends = sized(size, |[x, y]| {
        if (x == 0 || x == 8_191) && y < 32 {
            [1.0; 4]
        } else {
            [0.0; 4]
        }
    });
    // Ten pixels down, a tenth of a pixel to the right or left. Try a
    // sharp shadow and one with just enough blur for the vertical pass.
    for (angle, softness) in [(17_943, 0), (-17_943, 0), (17_943, 60), (-17_943, 60)] {
        let cast = shadow(&[
            ("shadow_red", 255),
            ("opacity_percent", 100),
            ("distance_basis_points", 1_563),
            ("angle_centidegrees", angle),
            ("softness_basis_points", softness),
        ]);
        let result = drawn(&compositor, size, &[Layer::picture(&ends, vec![cast])]);
        let red = |x: usize| result.pixels[4 * (35 * 8_192 + x)];
        for x in [0, 8_191] {
            assert!(
                (red(x) - 0.9).abs() < 0.004,
                "angle {angle}, softness {softness}, column {x}: {}",
                red(x)
            );
        }
    }
}

#[test]
fn a_soft_shadow_has_the_same_edges_with_and_without_room_around_the_frame() {
    let Some(compositor) = compositor() else {
        return;
    };
    // Compare the first row outside an opaque rectangle. The smaller
    // frame has space for the whole filter on both sides. Keep the offset
    // and softness the same in pixels when the frame height changes.
    for (angle, reach, ends) in [
        (18_000, 2, false),
        (-17_486, 1_569, false),
        (9_000, 297, true),
        (-9_000, 297, true),
        (17_486, 1_569, false),
        (0, 2, false),
    ] {
        let tall = angle == 0 || angle == 18_000;
        let edges = |side: u32| {
            let size = if tall { (64, side) } else { (side, 64) };
            let plate = sized(size, |[x, y]| {
                let (along, across) = if tall { (y, x) } else { (x, y) };
                if across < 32 && (!ends || along == 0 || along == i64::from(side) - 1) {
                    [1.0; 4]
                } else {
                    [0.0; 4]
                }
            });
            let (distance, softness) = if tall {
                let unit = 8_192 / i64::from(side);
                (reach * unit, 3 * unit)
            } else {
                (reach, 1_000)
            };
            let cast = shadow(&[
                ("shadow_red", 255),
                ("opacity_percent", 100),
                ("distance_basis_points", distance),
                ("angle_centidegrees", angle),
                ("softness_basis_points", softness),
            ]);
            let image = drawn(&compositor, size, &[Layer::picture(&plate, vec![cast])]);
            [0, 1, 2, side - 3, side - 2, side - 1].map(|at| {
                let (x, y) = if tall { (32, at) } else { (at, 32) };
                image.pixels[4 * (y * size.0 + x) as usize]
            })
        };
        let reference = edges(64);
        let actual = edges(8_192);
        assert!(reference.iter().any(|&r| r > 0.0));
        assert!(
            reference
                .iter()
                .zip(actual)
                .all(|(a, b)| (a - b).abs() < 0.004),
            "angle {angle}: {actual:?} instead of {reference:?}"
        );
    }
}
