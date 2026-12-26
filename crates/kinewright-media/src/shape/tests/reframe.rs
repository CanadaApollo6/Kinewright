//! Reframe selects a rectangle of the generated source before placement.

use kinewright_core::{ClipId, ParentLink};

use super::{
    BLUE, BlendMode, Effect, GREY, ORANGE, SHAPE_HEIGHT, SHAPE_OUTLINE_WIDTH, SHAPE_WIDTH,
    ShapeKind, assert_r27, document_sized, effect, horizontal_blur, linear, look, matched, opacity,
    plate, px, renderer, shape, solid, working,
};

fn orange(width: i64, height: i64) -> Effect {
    look(&[
        (SHAPE_WIDTH, width),
        (SHAPE_HEIGHT, height),
        (SHAPE_OUTLINE_WIDTH, 0),
    ])
}

fn square(focus: i64) -> Effect {
    effect(
        2,
        "reframe",
        &[
            ("target_aspect_basis_points", 10_000),
            ("focus_x_percent", focus),
        ],
    )
}

#[test]
fn the_focus_selects_opposite_halves_of_an_ellipse() {
    let Some(mut r) = renderer() else { return };
    let mut draw = |crop| {
        let ellipse = shape(2, ShapeKind::Ellipse, orange(5_000, 5_000), vec![crop]);
        let frame = document_sized((160, 80), vec![plate(), ellipse]);
        matched(&mut r, &frame, 4, "square crop of an ellipse")
    };
    // The centre at x=80 lands on the far edge of each 80-pixel crop.
    let halves = [0, 100].map(|focus| draw(square(focus)));
    let red = halves.each_ref().map(|image| px(image, 150, 40)[0]);
    println!("SHAPE_REFRAME red at (150,40) for left and right focus {red:?}");
    for (image, inside, outside) in [(&halves[0], 150, 10), (&halves[1], 10, 150)] {
        assert_r27(&px(image, inside, 40), &linear(ORANGE), "kept half");
        assert_r27(&px(image, outside, 40), &linear(GREY), "other half");
    }

    // 16 basis points past centre move the left edge from x=40 to x=39.488.
    let precise = effect(
        2,
        "reframe",
        &[
            ("target_aspect_basis_points", 10_000),
            ("focus_x_percent", 0),
            ("focus_x_basis_points", 5_016),
        ],
    );
    let red = px(&draw(precise), 39, 40)[0];
    let fill = (red - linear(GREY)[0]) / (linear(ORANGE)[0] - linear(GREY)[0]);
    println!("SHAPE_REFRAME at 5016 bp, left edge coverage {fill}");
    assert!((0.46..0.54).contains(&fill), "left edge coverage {fill}");
}

#[test]
fn crop_and_mask_cut_the_reframed_picture_before_its_shadow() {
    let Some(mut r) = renderer() else { return };
    let shift = effect(1, "transform", &[("x_basis_points", -1_250)]);
    let parent = solid(2, BLUE, BlendMode::Normal, vec![shift, opacity(2, 0)]);
    for blur in [false, true] {
        for shadow in [false, true] {
            let mut effects = vec![
                square(0),
                effect(3, "transform", &[("scale_x_percent", 50)]),
                effect(4, "crop", &[("right_percent", 10)]),
                effect(5, "mask", &[("height_percent", 30)]),
            ];
            if blur {
                effects.push(effect(
                    6,
                    "gaussian_blur",
                    &[("radius_basis_points", 150), ("horizontal_percent", 0)],
                ));
            }
            if shadow {
                effects.push(effect(
                    7,
                    "drop_shadow",
                    &[
                        ("distance_basis_points", 1_000),
                        ("angle_centidegrees", 9_000),
                        ("softness_basis_points", 0),
                        ("opacity_percent", 100),
                    ],
                ));
            }
            let mut card = shape(3, ShapeKind::Rectangle, orange(5_000, 5_000), effects);
            card.parent = Some(Box::new(ParentLink {
                clip: Some(ClipId(2)),
                ..ParentLink::default()
            }));
            let frame = document_sized((160, 80), vec![plate(), parent.clone(), card]);
            let label = format!("blur {blur}, shadow {shadow}");
            let image = if blur || shadow {
                working(&mut r, &frame, 4)
            } else {
                matched(&mut r, &frame, 4, &label)
            };
            // Reframe leaves x=120..160. Crop ends at 144, half scale about
            // x=80 gives 100..112, and the parent moves it 20 pixels left.
            for (x, y, color) in [
                (79, 40, GREY),
                (80, 40, ORANGE),
                (91, 40, ORANGE),
                (85, 27, GREY),
                (85, 28, ORANGE),
                (92, 40, if shadow { [0; 3] } else { GREY }),
                (100, 40, GREY),
            ] {
                assert_r27(
                    &px(&image, x, y),
                    &linear(color),
                    &format!("{label} at {x},{y}"),
                );
            }
        }
    }
}

#[test]
fn moving_a_reframed_shape_cannot_reveal_the_discarded_pixels() {
    let Some(mut r) = renderer() else { return };
    for blur in [false, true] {
        let mut draw = |crop: Option<Effect>| {
            let mut effects = vec![effect(
                3,
                "transform",
                &[("x_basis_points", -2_550), ("y_percent", 25)],
            )];
            effects.extend(crop);
            if blur {
                effects.push(horizontal_blur(0));
            }
            let wide = shape(2, ShapeKind::Rectangle, orange(20_000, 10_000), effects);
            let frame = document_sized((100, 200), vec![plate(), wide]);
            if blur {
                working(&mut r, &frame, 4)
            } else {
                matched(&mut r, &frame, 4, "portrait crop")
            }
        };
        let whole = draw(None);
        let same = effect(2, "reframe", &[("target_aspect_basis_points", 5_000)]);
        assert_eq!(whole.pixels, draw(Some(same)).pixels);
        assert_r27(&px(&whole, 99, 100), &linear(ORANGE), "original overhang");

        let mut disabled = square(0);
        disabled.enabled = false;
        assert_eq!(whole.pixels, draw(Some(disabled)).pixels);

        let bottom = effect(
            2,
            "reframe",
            &[
                ("target_aspect_basis_points", 10_000),
                ("focus_y_percent", 100),
            ],
        );
        let image = draw(Some(bottom));
        // The bottom half fills the layer. The right edge lands on the
        // centre of pixel 74, which the rasterizer excludes.
        for (x, y, color) in [
            (74, 100, GREY),
            (73, 100, ORANGE),
            (40, 49, GREY),
            (40, 50, ORANGE),
            (40, 149, ORANGE),
            (40, 150, GREY),
        ] {
            assert_r27(
                &px(&image, x, y),
                &linear(color),
                &format!("blur {blur} at {x},{y}"),
            );
        }
    }
}
