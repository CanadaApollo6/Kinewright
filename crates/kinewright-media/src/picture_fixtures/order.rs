//! What comes before the effects and what comes after: sources of every shape,
//! keys, colour, transforms, mattes, transitions and shots.

use kinewright_core::{BlendMode, Effect, EffectId, MatteChannel, TransitionAxis};

use super::{
    BELOW, HEIGHT, SIZE, Values, WIDTH, badge, blur, close, compositor, effect, frame, glow,
    layers::{Layer, drawn, flat, seen, sized},
    matches, picture, picture_twin, plate, shadow,
};
use crate::{
    compositor::{Compositor, MatteRenderTarget},
    frame::WorkingFrame,
    mo3_fixtures::{ONE_STEP, difference},
    timeline::{TransitionCoverage, TransitionRenderParams},
};

fn transform(values: Values) -> Effect {
    effect(1, "transform", values)
}

fn halos() -> Vec<Effect> {
    vec![
        glow(&[("threshold_percent", 20), ("radius_basis_points", 600)]),
        shadow(&[
            ("distance_basis_points", 700),
            ("softness_basis_points", 400),
        ]),
    ]
}

fn ground() -> Layer {
    Layer::picture(&flat(SIZE, BELOW), vec![])
}

/// A source of any size: a green screen with a bright shape on it.
#[allow(clippy::cast_precision_loss)]
fn screen(size: (u32, u32)) -> WorkingFrame {
    let sides = [f64::from(size.0), f64::from(size.1)];
    sized(size, |[x, y]| {
        let (u, v) = ((x as f64 + 0.5) / sides[0], (y as f64 + 0.5) / sides[1]);
        if (0.3..0.7).contains(&u) && (0.25..0.6).contains(&v) {
            [0.9, 0.2 + 0.5 * v, 0.6 * u, 1.0]
        } else {
            [0.0, 1.0, 0.0, 1.0]
        }
    })
}

/// Glow and shadow against the exact ones of what the layer shows without
/// them. Everything it shows has to be inside the frame.
fn casts(compositor: &Compositor, make: impl Fn(Vec<Effect>) -> Layer, label: &str) {
    let around = picture_twin::reach(&halos(), HEIGHT);
    let shape = seen(compositor, SIZE, || make(vec![]), around);
    let expected = picture_twin::halos(&shape, &halos(), false);
    let actual = drawn(compositor, SIZE, &[ground(), make(halos())]);
    close(&actual, &picture_twin::over(&expected, &[], BELOW), label);
}

fn key() -> Effect {
    effect(
        5,
        "chroma_key",
        &[
            ("key_green", 255),
            ("threshold_percent", 30),
            ("softness_percent", 10),
        ],
    )
}

fn small() -> Effect {
    transform(&[("scale_percent", 60), ("rotation_centidegrees", 1_000)])
}

#[test]
fn a_halo_follows_the_picture_that_is_left() {
    let Some(compositor) = compositor() else {
        return;
    };
    let with = |source: (u32, u32), before: Vec<Effect>| {
        move |more: Vec<Effect>| {
            let stack = before.iter().cloned().chain(more).collect();
            Layer::picture(&screen(source), stack)
        }
    };
    casts(&compositor, with(SIZE, vec![key()]), "a key");
    let grade = effect(
        6,
        "primary_correction",
        &[("exposure_milli_stops", 1_000), ("saturation_percent", 40)],
    );
    casts(&compositor, with(SIZE, vec![grade, small()]), "a grade");
    let square = effect(
        7,
        "reframe",
        &[
            ("target_aspect_basis_points", 10_000),
            ("focus_x_percent", 60),
        ],
    );
    casts(&compositor, with(SIZE, vec![square, small()]), "a reframe");
    for source in [(40, 160), (101, 57), (1, 1)] {
        let label = format!("a source of {source:?}");
        casts(&compositor, with(source, vec![small()]), &label);
    }
}

/// A blur's radius is a share of the source's own height and round in it, so
/// it stretches with a source that the frame stretches.
#[test]
fn a_blur_is_round_in_its_source() {
    let Some(compositor) = compositor() else {
        return;
    };
    let square = effect(7, "reframe", &[("target_aspect_basis_points", 10_000)]);
    let cases = [
        ((40, 160), 0.25, vec![]),
        ((101, 57), 101.0 / 57.0, vec![]),
        ((1, 1), 1.0, vec![]),
        (SIZE, 1.0, vec![square]),
    ];
    for (source, aspect, before) in cases {
        for edge in [0, 1] {
            let soft = blur(&[("radius_basis_points", 900), ("edge_token", edge)]);
            let around = picture_twin::reach(std::slice::from_ref(&soft), HEIGHT);
            let make = |more: Vec<Effect>| {
                let stack = before.iter().cloned().chain(more).collect();
                Layer::picture(&screen(source), stack)
            };
            let own = seen(&compositor, SIZE, || make(vec![]), around);
            let stack = [soft];
            let expected = picture_twin::layer_of(&own, aspect, &stack);
            let actual = drawn(&compositor, SIZE, &[ground(), make(stack.to_vec())]);
            let label = format!("a blur of {source:?}, edge {edge}");
            close(&actual, &picture_twin::over(&expected, &[], BELOW), &label);
        }
    }
}

/// The key and the colour come before the blur, so a soft edge has none of the
/// screen it was keyed from.
#[test]
fn a_key_and_a_grade_come_before_a_blur() {
    let Some(compositor) = compositor() else {
        return;
    };
    let grade = effect(6, "primary_correction", &[("exposure_milli_stops", 1_000)]);
    let soft = blur(&[("radius_basis_points", 900)]);
    let around = picture_twin::reach(std::slice::from_ref(&soft), HEIGHT);
    let before = [key(), grade];
    let bare = || Layer::picture(&screen(SIZE), before.to_vec());
    let own = seen(&compositor, SIZE, bare, around);
    // Its colour is the source's where it is clear, not black.
    let mut stack = vec![soft.clone()];
    stack.extend(before.clone());
    let actual = drawn(
        &compositor,
        SIZE,
        &[ground(), Layer::picture(&screen(SIZE), stack)],
    );
    let expected = picture_twin::layer(&own, &[soft]);
    close(
        &actual,
        &picture_twin::over(&expected, &[], BELOW),
        "a keyed and graded blur",
    );
}

#[test]
fn a_transform_carries_the_blur_and_not_the_halos() {
    let Some(compositor) = compositor() else {
        return;
    };
    let faded = || blur(&[("radius_basis_points", 300), ("edge_token", 1)]);
    let off_centre = || {
        transform(&[
            ("scale_percent", 50),
            ("scale_x_percent", 140),
            ("rotation_centidegrees", -2_500),
            ("anchor_x_basis_points", 2_000),
            ("anchor_y_basis_points", 8_000),
        ])
    };
    let larger = || transform(&[("scale_percent", 160), ("x_percent", 10)]);
    let upside_down = || transform(&[("scale_percent", 80), ("rotation_centidegrees", 18_000)]);
    for (label, change) in [
        ("an anchor off centre", off_centre()),
        ("larger than the frame", larger()),
        ("upside down", upside_down()),
    ] {
        let mut stack = halos();
        stack.push(change.clone());
        matches(&compositor, badge, &stack, label);
        stack.push(faded());
        matches(&compositor, badge, &stack, &format!("{label}, blurred"));
    }
}

fn left_half() -> WorkingFrame {
    #[allow(clippy::cast_precision_loss)]
    frame(|[x, y]| {
        let out = (x as f64 - 80.0).hypot(y as f64 - 54.0);
        let there = ((34.0 - out) / 6.0).clamp(0.0, 1.0);
        [0.5 * there, 0.5 * there, 0.5 * there, there]
    })
}

#[test]
fn a_halo_follows_every_kind_of_matte() {
    let Some(compositor) = compositor() else {
        return;
    };
    for channel in MatteChannel::ALL {
        for invert in [false, true] {
            let make = |more: Vec<Effect>| {
                let stack = std::iter::once(small()).chain(more).collect();
                let matte = Layer::picture(&left_half(), vec![]);
                Layer::picture(&frame(plate), stack).matte(channel, invert, Some(matte))
            };
            let label = format!("a matte by {channel:?}, inverted {invert}");
            casts(&compositor, make, &label);
        }
    }
}

/// A layer that is a matte is one with its blur and halos.
#[test]
fn a_matte_has_the_effects_of_its_layer() {
    let Some(compositor) = compositor() else {
        return;
    };
    let mut stack = halos();
    stack.push(blur(&[("radius_basis_points", 200), ("edge_token", 1)]));
    let matte = picture_twin::layer(&picture(badge, &stack), &stack);
    let shaped = Layer::picture(&frame(plate), vec![]).matte(
        MatteChannel::Alpha,
        false,
        Some(Layer::picture(&frame(badge), stack)),
    );
    let actual = drawn(&compositor, SIZE, &[ground(), shaped]);
    let expected = matte.map(|at, [.., cover]| plate(at).map(|value| value * cover));
    close(
        &actual,
        &picture_twin::over(&expected, &[], BELOW),
        "a matte with effects",
    );
}

/// A slide moves the layer with its halos, a wipe uncovers them, and a push
/// moves what is below as it does without them.
#[test]
fn a_transition_takes_the_finished_layer() {
    let Some(compositor) = compositor() else {
        return;
    };
    let below = || Layer::picture(&frame(plate), vec![]);
    let own = |more: Vec<Effect>| Layer::picture(&frame(badge), more);
    let image = |layer: Layer| drawn(&compositor, SIZE, &[below(), layer]);
    let still = TransitionRenderParams::default();
    let slide = |x| TransitionRenderParams {
        offset: [x, 0.0],
        ..still
    };
    let mut stack = halos();
    let slid = image(own(stack.clone()).moving(slide(0.25)));
    stack.push(transform(&[("x_percent", 25)]));
    assert_eq!(slid, image(own(stack)), "a slide is a move");

    let right = TransitionCoverage {
        axis: TransitionAxis::Horizontal,
        below_edge: false,
        edge: 0.5,
    };
    let wipe = TransitionRenderParams {
        coverage: Some(right),
        ..still
    };
    let (whole, bare) = (image(own(halos())), image(own(vec![]).moving(slide(2.0))));
    let half = image(own(halos()).moving(wipe));
    let push = TransitionRenderParams {
        backdrop: Some([-0.5, 0.0]),
        ..wipe
    };
    let pushed = image(own(halos()).moving(push));
    let without = image(own(vec![]).moving(push));
    for (at, shown) in half.pixels.iter().enumerate() {
        let left = (at / 4) % WIDTH < WIDTH / 2;
        let expected = if left { &bare } else { &whole };
        assert!((shown - expected.pixels[at]).abs() <= ONE_STEP, "a wipe");
        if left {
            assert_eq!(pushed.pixels[at], without.pixels[at], "a push");
        }
    }
    assert!(difference(&pushed, &without) > 0.05, "a push has the halos");
}

/// Inside a shot there may be nothing below, so an adjustment's shadow shows.
#[test]
fn an_adjustment_in_a_shot_casts_what_its_layers_would() {
    let Some(compositor) = compositor() else {
        return;
    };
    let own = || Layer::picture(&frame(badge), vec![]);
    let nothing = frame(|_| [0.0; 4]);
    let cast = Layer::adjustment(&nothing, halos());
    let shot = Layer::shot(vec![own(), cast], vec![]);
    let actual = drawn(&compositor, SIZE, &[ground(), shot]);
    let expected = picture_twin::halos(&picture(badge, &halos()), &halos(), false);
    close(
        &actual,
        &picture_twin::over(&expected, &[], BELOW),
        "an adjustment's halos",
    );
    // On the shot itself they are the same.
    let shot = Layer::shot(vec![own()], halos());
    let whole = drawn(&compositor, SIZE, &[ground(), shot]);
    assert!(difference(&whole, &actual) <= 3.0 * ONE_STEP);
}

/// The matte of a colour node is shown as it is, without the layer's effects.
#[test]
fn a_matte_view_has_no_picture_effects() {
    let Some(compositor) = compositor() else {
        return;
    };
    let node = effect(
        6,
        "primary_correction",
        &[
            ("exposure_milli_stops", 1_000),
            ("matte_enabled", 1),
            ("matte_window_count", 1),
        ],
    );
    let view = |more: Vec<Effect>| {
        let mut stack = vec![node.clone()];
        stack.extend(more);
        let layer = Layer::picture(&frame(plate), stack);
        let target = MatteRenderTarget {
            layer_index: 0,
            clip: kinewright_core::ClipId(1),
            effect: EffectId(6),
        };
        compositor
            .render_matte(SIZE, &[layer.drawn()], None, target)
            .expect("the matte renders")
    };
    let bare = view(vec![]);
    assert!(bare.contains(&0) && bare.contains(&255), "a window");
    let mut stack = halos();
    stack.push(blur(&[]));
    assert_eq!(view(stack), bare);
}

/// Every mode takes the layer and its shadow as one, soft edges included.
#[test]
fn a_blurred_layer_blends_as_one_picture() {
    let Some(compositor) = compositor() else {
        return;
    };
    let stack = [
        blur(&[("radius_basis_points", 500), ("edge_token", 1)]),
        shadow(&[("distance_basis_points", 900), ("shadow_red", 200)]),
    ];
    let own = picture_twin::layer(&picture(badge, &stack), &stack);
    for mode in BlendMode::ALL {
        let layer = Layer::picture(&frame(badge), stack.to_vec()).blend(mode);
        close(
            &drawn(&compositor, SIZE, &[ground(), layer]),
            &picture_twin::blended(&own, &stack, mode, BELOW),
            &format!("a blurred layer in {mode:?}"),
        );
    }
}

#[test]
fn a_parent_places_a_blurred_layer_once_before_its_glow_and_shadow() {
    let Some(compositor) = compositor() else {
        return;
    };
    // At 192 by 108, rotate clockwise by a quarter turn after scaling
    // horizontally to 75% and vertically to 125%. Then offset the centre.
    let position = transform(&[
        ("scale_x_percent", 75),
        ("scale_y_percent", 125),
        ("rotation_centidegrees", 9_000),
        ("x_percent", 30),
        ("y_percent", -10),
    ]);
    let parent = crate::carrier::Carrier {
        rows: [
            0.0,
            1.25 * 108.0 / 192.0,
            0.6,
            -0.75 * 192.0 / 108.0,
            0.0,
            0.2,
        ],
    };
    let carried = TransitionRenderParams {
        carrier: Some(parent),
        ..TransitionRenderParams::default()
    };
    let feather = || {
        blur(&[
            ("radius_basis_points", 600),
            ("edge_token", 1),
            ("vertical_percent", 30),
        ])
    };
    let ground = || Layer::picture(&flat(SIZE, BELOW), vec![]);
    let subject = frame(badge);
    for (label, stack) in [
        ("blur", vec![feather()]),
        ("glow and shadow", halos()),
        ("all three", [vec![feather()], halos()].concat()),
    ] {
        let child = Layer::picture(&subject, stack.clone()).moving(carried);
        let mut own = Layer::picture(&subject, stack);
        own.effects.push(position.clone());
        let reference = drawn(&compositor, SIZE, &[ground(), own]);
        let actual = drawn(&compositor, SIZE, &[ground(), child]);
        close(&actual, &reference, label);
    }
}

#[test]
fn a_parent_zoom_keeps_the_source_detail_of_a_light_blur() {
    let Some(compositor) = compositor() else {
        return;
    };
    let pattern = sized((768, 432), |[x, y]| {
        if (x + y) % 6 < 3 {
            [1.0; 4]
        } else {
            [0.0, 0.0, 0.0, 1.0]
        }
    });
    // A turn alone must not take a picture past the 1× or 2× threshold.
    // At 4×, loss of source detail turns the black and white bars grey.
    for (scale, zoom, angle) in [
        (400, 4.0, 0),
        (100, 1.0, 100),
        (200, 2.0, 100),
        (400, 2.0, 9_000),
    ] {
        let turn = transform(&[("rotation_centidegrees", angle), ("scale_percent", scale)]);
        let soft = blur(&[("radius_basis_points", 20)]);
        let own = Layer::picture(&pattern, vec![soft.clone(), turn]);
        let mut stack = vec![soft];
        let (s, c) = match angle {
            0 => (0.0, 1.0),
            9_000 => {
                stack.push(transform(&[("scale_percent", 200)]));
                (1.0, 0.0)
            }
            _ => 1.0_f32.to_radians().sin_cos(),
        };
        let carried = Layer::picture(&pattern, stack).moving(TransitionRenderParams {
            carrier: Some(crate::carrier::Carrier {
                rows: [
                    c * zoom,
                    s * zoom * 9.0 / 16.0,
                    0.0,
                    -s * zoom * 16.0 / 9.0,
                    c * zoom,
                    0.0,
                ],
            }),
            ..TransitionRenderParams::default()
        });
        let expected = drawn(&compositor, SIZE, &[own]);
        if angle == 0 {
            assert!(expected.pixels[..24].iter().step_by(4).any(|&r| r > 0.8));
        }
        let actual = drawn(&compositor, SIZE, &[carried]);
        close(&actual, &expected, "inherited zoom");
    }
}
