//! Light: how a glow goes through blend modes, shots, thresholds and dips, and
//! what happens when a frame cannot hold it.

use kinewright_core::{BlendMode, LinearRgbaImage, MediaError};

use super::{
    BELOW, SIZE, TOLERANCE, WIDTH, badge, blur, close, compositor, effect, frame, glow,
    layers::{Layer, drawn, flat, sized, try_drawn},
    opacity, picture, picture_twin, plate, shadow,
};
use crate::{
    mo3_fixtures::{ONE_STEP, difference},
    timeline::TransitionRenderParams,
};

fn pixel(image: &LinearRgbaImage, x: usize, y: usize) -> [f32; 3] {
    let at = (y * image.width as usize + x) * 4;
    [0, 1, 2].map(|channel| image.pixels[at + channel])
}

fn refused(result: Result<LinearRgbaImage, MediaError>, layer: usize, label: &str) {
    match result {
        Err(MediaError::NonFiniteRender { layer: got, .. }) => assert_eq!(got, layer, "{label}"),
        other => panic!(
            "{label}: expected a refusal, got {:?}",
            other.map(|image| pixel(&image, 40, 8))
        ),
    }
}

/// Bright on the left half, nothing on the right.
fn half(size: (u32, u32), light: f64) -> crate::frame::WorkingFrame {
    let middle = i64::from(size.0 / 2);
    sized(size, |[x, _]| {
        if x < middle {
            [light, light, light, 1.0]
        } else {
            [0.0; 4]
        }
    })
}

/// A frame holds 65504 at most. What does not fit is refused by name, on the
/// timeline and inside a shot, and what does fit is drawn as it is.
#[test]
fn light_past_what_a_frame_holds_is_refused() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 16);
    let wide = |strength| {
        glow(&[
            ("threshold_percent", 0),
            ("radius_basis_points", 2_500),
            ("strength_percent", strength),
        ])
    };
    let ground = |light: f64| Layer::picture(&flat(size, [light; 3]), vec![]);
    // Beside the shape the glow alone is near 19000: fine over 1000, and too
    // much over 50000.
    let bright = || Layer::picture(&half(size, 12_000.0), vec![wide(400)]);
    let fits = drawn(&compositor, size, &[ground(1_000.0), bright()]);
    assert!(pixel(&fits, 32, 8)[0] > 15_000.0);
    refused(
        try_drawn(&compositor, size, &[ground(50_000.0), bright()]),
        1,
        "a glow over a bright picture",
    );
    let shot = || Layer::shot(vec![ground(50_000.0), bright()], vec![]);
    refused(
        try_drawn(&compositor, size, &[ground(0.1), shot()]),
        1,
        "the same in a shot",
    );
    // A shot with light in it, laid over a bright picture.
    let lit = Layer::shot(vec![bright()], vec![]);
    refused(
        try_drawn(&compositor, size, &[ground(50_000.0), lit]),
        1,
        "a shot over a bright picture",
    );
    // The layer's own light: 20000 and four times as much again.
    let whole = Layer::picture(&flat(size, [20_000.0; 3]), vec![wide(400)]);
    refused(
        try_drawn(&compositor, size, &[ground(0.1), whole]),
        1,
        "a glow over its own layer",
    );
    let many = Layer::picture(&half(size, 9_000.0), vec![wide(400), wide(400)]);
    refused(
        try_drawn(&compositor, size, &[ground(0.1), many]),
        1,
        "two glows",
    );
}

/// The light a pixel gives off may be more than a frame holds as long as what
/// reaches each pixel is not.
#[test]
fn a_glow_is_not_cut_off_before_it_spreads() {
    let Some(compositor) = compositor() else {
        return;
    };
    let lamp = |[x, y]: [i64; 2]| {
        let on = f64::from(u8::from((94..98).contains(&x) && (50..54).contains(&y)));
        [30_000.0 * on, 6_000.0 * on, 0.0, on]
    };
    let stack = [glow(&[
        ("threshold_percent", 0),
        ("radius_basis_points", 800),
        ("strength_percent", 400),
    ])];
    let ground = Layer::picture(&frame(|_| [0.0, 0.0, 0.0, 1.0]), vec![]);
    let top = Layer::picture(&frame(lamp), stack.to_vec());
    let mut actual = drawn(&compositor, SIZE, &[ground, top]);
    let own = picture_twin::layer(&picture(lamp, &stack), &stack);
    let expected = picture_twin::over(&own, &stack, [0.0; 3]);
    // The renderer's Gaussian ends at three and a half deviations. What a lamp
    // this bright would still give off further out is left out here.
    for (at, value) in actual.pixels.iter_mut().enumerate() {
        let (x, y) = (at / 4 % WIDTH, at / 4 / WIDTH);
        if x.abs_diff(96) > 11 || y.abs_diff(52) > 11 {
            *value = expected.pixels[at];
        }
    }
    close(&actual, &expected, "a lamp");
}

/// A layer and its glow go through a blend mode as one picture.
#[test]
fn a_glow_goes_through_the_blend_mode_with_its_layer() {
    let Some(compositor) = compositor() else {
        return;
    };
    let ground = frame(|_| [BELOW[0], BELOW[1], BELOW[2], 1.0]);
    let own = frame(badge);
    for mode in BlendMode::ALL {
        for percent in [100, 40] {
            let stack = [
                glow(&[("threshold_percent", 10), ("radius_basis_points", 700)]),
                shadow(&[("distance_basis_points", 500)]),
                opacity(4, percent),
            ];
            let layers = [
                Layer::picture(&ground, vec![]),
                Layer::picture(&own, stack.to_vec()).blend(mode),
            ];
            let actual = drawn(&compositor, SIZE, &layers);
            let layer = picture_twin::layer(&picture(badge, &stack), &stack);
            let expected = picture_twin::blended(&layer, &stack, mode, BELOW);
            close(&actual, &expected, &format!("{mode:?} at {percent}%"));
        }
    }
}

/// A white disc with a glow over dark blue, on a line from its middle out.
/// Nothing on its soft edge is brighter than both sides of it, and the white
/// light around it does to the blue what the mode says white does.
#[test]
fn no_ring_shows_where_a_glowing_shape_ends() {
    let Some(compositor) = compositor() else {
        return;
    };
    let below = [0.1, 0.1, 0.5];
    let disc = frame(|[x, y]| {
        #[allow(clippy::cast_precision_loss)]
        let out = (x as f64 + 0.5 - 96.0).hypot(y as f64 + 0.5 - 54.0);
        let there = ((30.0 - out) / 4.0).clamp(0.0, 1.0);
        [there; 4]
    });
    let light = glow(&[("threshold_percent", 0), ("radius_basis_points", 300)]);
    for mode in BlendMode::ALL {
        let layers = [
            Layer::picture(&flat(SIZE, below), vec![]),
            Layer::picture(&disc, vec![light.clone()]).blend(mode),
        ];
        let image = drawn(&compositor, SIZE, &layers);
        for channel in 0..3 {
            let line: Vec<f32> = (96..WIDTH).map(|x| pixel(&image, x, 54)[channel]).collect();
            for (out, pair) in line.windows(2).enumerate() {
                assert!(
                    pair[1] <= pair[0] + 2.0 * ONE_STEP,
                    "{mode:?}, channel {channel}, {out} from the middle: {pair:?}"
                );
            }
            #[allow(clippy::cast_possible_truncation)]
            let below = below[channel] as f32;
            let halo = line[29];
            let expected = match mode {
                BlendMode::Multiply | BlendMode::Darken => below,
                _ => continue,
            };
            assert!((halo - expected).abs() <= ONE_STEP, "{mode:?}: {halo}");
        }
    }
}

/// A white block with hard edges, so that every pixel is all there or not at
/// all, and only its light lies between.
fn block(size: (u32, u32)) -> crate::frame::WorkingFrame {
    sized(size, |[x, y]| {
        let on = (20..44).contains(&x) && (10..26).contains(&y);
        if on { [0.8, 0.6, 0.3, 1.0] } else { [0.0; 4] }
    })
}

fn far_glow() -> kinewright_core::Effect {
    glow(&[("threshold_percent", 0), ("radius_basis_points", 1_500)])
}

/// Over black, a shot shows what its layers show without one, light included.
/// Multiply, Overlay and Darken are the exception a shot always had: over
/// nothing they show the layer itself, so there they may only be brighter.
#[test]
fn a_shot_keeps_the_light_below_a_blend_mode() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 36);
    let black = || Layer::picture(&flat(size, [0.0; 3]), vec![]);
    let lit = || Layer::picture(&block(size), vec![far_glow()]);
    let grey = flat(size, [0.2, 0.2, 0.2]);
    let above = |mode, percent, glows: bool| {
        let mut effects = vec![opacity(4, percent)];
        if glows {
            effects.push(effect(1, "transform", &[("scale_percent", 30)]));
            effects.push(far_glow());
        }
        Layer::picture(&grey, effects).blend(mode)
    };
    for mode in BlendMode::ALL {
        for (percent, glows) in [(100, false), (60, false), (100, true)] {
            let label = format!("{mode:?} at {percent}%, glowing {glows}");
            let flat = drawn(
                &compositor,
                size,
                &[black(), lit(), above(mode, percent, glows)],
            );
            let shot = Layer::shot(vec![lit(), above(mode, percent, glows)], vec![]);
            let shot = drawn(&compositor, size, &[black(), shot]);
            let needs_something = matches!(
                mode,
                BlendMode::Multiply | BlendMode::Overlay | BlendMode::Darken
            );
            if needs_something {
                for (at, (shot, flat)) in shot.pixels.iter().zip(&flat.pixels).enumerate() {
                    assert!(
                        *shot >= flat - 3.0 * ONE_STEP,
                        "{label} erases light at {},{}: {shot} for {flat}",
                        at / 4 % 64,
                        at / 256
                    );
                }
            } else {
                let worst = difference(&shot, &flat);
                assert!(worst <= 3.0 * ONE_STEP, "{label}: {worst}");
            }
        }
        // An adjustment has no picture of its own, so none is excepted.
        for stack in [vec![], vec![far_glow()], vec![opacity(4, 50)]] {
            let above = || Layer::adjustment(&grey, stack.clone()).blend(mode);
            let flat = drawn(&compositor, size, &[black(), lit(), above()]);
            let shot = Layer::shot(vec![lit(), above()], vec![]);
            let shot = drawn(&compositor, size, &[black(), shot]);
            let worst = difference(&shot, &flat);
            let label = format!("{mode:?} adjustment with {} effects", stack.len());
            assert!(worst <= 4.0 * ONE_STEP, "{label}: {worst}");
        }
    }
}

/// The numbers of the rule: light at half white, and what each mode makes of a
/// grey card over it, in a shot that is itself over a colour.
#[test]
fn a_shot_blends_with_light_as_far_as_it_is_there() {
    let Some(compositor) = compositor() else {
        return;
    };
    let ground = || Layer::picture(&flat(SIZE, BELOW), vec![]);
    let light = [glow(&[
        ("threshold_percent", 0),
        ("radius_basis_points", 900),
    ])];
    let under = picture_twin::layer(&picture(badge, &light), &light);
    for mode in BlendMode::ALL {
        let card = frame(|_| [0.2 * 0.7, 0.4 * 0.7, 0.1 * 0.7, 0.7]);
        let shot = Layer::shot(
            vec![
                Layer::picture(&frame(badge), light.to_vec()),
                Layer::picture(&card, vec![]).blend(mode),
            ],
            vec![],
        );
        let both = under.map(|_, below| {
            picture_twin::over_in_shot([0.2 * 0.7, 0.4 * 0.7, 0.1 * 0.7, 0.7], mode, below)
        });
        let expected = picture_twin::over(&both, &[], BELOW);
        let actual = drawn(&compositor, SIZE, &[ground(), shot]);
        close(&actual, &expected, &format!("{mode:?} over light"));
    }
}

/// A threshold looks at a pixel's own colour where the layer covers something,
/// however little of it is there.
#[test]
fn a_soft_edge_glows_like_the_shape_it_ends() {
    let Some(compositor) = compositor() else {
        return;
    };
    // Red at four times white, and a quarter there along the edge.
    let lamp = |[x, y]: [i64; 2]| {
        let edge = if (70..110).contains(&x) && (40..70).contains(&y) {
            1.0
        } else if (60..120).contains(&x) && (30..80).contains(&y) {
            0.25
        } else {
            0.0
        };
        [4.0 * edge, 0.0, 0.0, edge]
    };
    for threshold in [50, 100] {
        let stack = [glow(&[("threshold_percent", threshold)])];
        let layers = [
            Layer::picture(&frame(|_| [BELOW[0], BELOW[1], BELOW[2], 1.0]), vec![]),
            Layer::picture(&frame(lamp), stack.to_vec()),
        ];
        let actual = drawn(&compositor, SIZE, &layers);
        let own = picture_twin::layer(&picture(lamp, &stack), &stack);
        close(
            &actual,
            &picture_twin::over(&own, &stack, BELOW),
            &format!("a soft edge above {threshold}%"),
        );
    }
}

/// Light alone is as bright as it is: a faint halo in a shot does not pass a
/// threshold that a brighter surface does not.
#[test]
fn a_faint_halo_does_not_glow_again() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 36);
    let inside = || {
        let grey = sized(size, |[x, y]| {
            let on = f64::from(u8::from((20..44).contains(&x) && (10..26).contains(&y)));
            [0.5 * on, 0.5 * on, 0.5 * on, on]
        });
        let faint = glow(&[
            ("threshold_percent", 0),
            ("radius_basis_points", 1_500),
            ("strength_percent", 20),
        ]);
        vec![Layer::picture(&grey, vec![faint])]
    };
    let black = || Layer::picture(&flat(size, [0.0; 3]), vec![]);
    let high = || glow(&[("threshold_percent", 90), ("radius_basis_points", 1_500)]);
    let bare = drawn(&compositor, size, &[black(), Layer::shot(inside(), vec![])]);
    assert!(pixel(&bare, 45, 18)[0] > 0.02, "there is a halo");
    let on_the_shot = Layer::shot(inside(), vec![high()]);
    let on_the_shot = drawn(&compositor, size, &[black(), on_the_shot]);
    assert!(difference(&on_the_shot, &bare) <= ONE_STEP);
    let mut within = inside();
    within.push(Layer::adjustment(&flat(size, [0.0; 3]), vec![high()]));
    let within = drawn(&compositor, size, &[black(), Layer::shot(within, vec![])]);
    assert!(difference(&within, &bare) <= ONE_STEP);

    // Below the threshold the light does glow, by its own brightness.
    let low = glow(&[("threshold_percent", 20), ("radius_basis_points", 1_500)]);
    let actual = drawn(
        &compositor,
        size,
        &[black(), Layer::shot(inside(), vec![low.clone()])],
    );
    let around = picture_twin::reach(std::slice::from_ref(&low), 36);
    let shape = picture_twin::Picture::new([64, 36], around, |[x, y]| {
        if !(0..64).contains(&x) || !(0..36).contains(&y) {
            return [0.0; 4];
        }
        let on = (20..44).contains(&x) && (10..26).contains(&y);
        #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
        let light = pixel(&bare, x as usize, y as usize).map(f64::from);
        [light[0], light[1], light[2], f64::from(u8::from(on))]
    });
    let expected = picture_twin::halos(&shape, &[low], true);
    close(
        &actual,
        &picture_twin::over(&expected, &[], [0.0; 3]),
        "a second glow",
    );
}

fn dip(mix: f32, white: f32) -> TransitionRenderParams {
    TransitionRenderParams {
        fade_mix: mix,
        fade_white: white,
        ..TransitionRenderParams::default()
    }
}

#[test]
fn a_dip_counts_the_soft_edge_of_a_mask_once() {
    let Some(compositor) = compositor() else {
        return;
    };
    let white = frame(|_| [1.0; 4]);
    let black = frame(|_| [0.0, 0.0, 0.0, 1.0]);
    let mask = effect(
        3,
        "mask",
        &[
            ("shape_token", 2),
            ("width_percent", 70),
            ("height_percent", 80),
            ("feather_percent", 30),
        ],
    );
    let draw = |effects, mix| {
        let layers = [
            Layer::picture(&white, vec![]),
            Layer::picture(&black, effects).moving(dip(mix, 0.0)),
        ];
        drawn(&compositor, SIZE, &layers)
    };
    // Blurring a solid black rectangle leaves it solid black. A dip from
    // that same black must leave the white behind its mask equally visible.
    let plain = draw(vec![mask.clone()], 0.0);
    for mix in [0.25, 0.5, 0.75] {
        let blurred = draw(
            vec![mask.clone(), blur(&[("radius_basis_points", 400)])],
            mix,
        );
        let error = difference(&plain, &blurred);
        assert!(error <= ONE_STEP, "dip {mix}: {error}");
    }
}

/// A dip is laid over the finished layer. Its first frame is the plain colour
/// where the layer lies, as it is without these effects.
#[test]
fn a_dip_covers_the_glow_and_the_shadow() {
    let Some(compositor) = compositor() else {
        return;
    };
    let ground = frame(|_| [BELOW[0], BELOW[1], BELOW[2], 1.0]);
    let bright = || glow(&[("threshold_percent", 50), ("strength_percent", 400)]);
    let red = || {
        shadow(&[
            ("shadow_red", 255),
            ("opacity_percent", 100),
            ("distance_basis_points", 1_000),
        ])
    };
    let small = || effect(1, "transform", &[("scale_percent", 60), ("x_percent", 8)]);
    let window = effect(
        3,
        "mask",
        &[
            ("shape_token", 2),
            ("width_percent", 70),
            ("height_percent", 80),
            ("feather_percent", 30),
        ],
    );
    let faded = blur(&[("radius_basis_points", 400), ("edge_token", 1)]);
    let soft = blur(&[("radius_basis_points", 400)]);
    let cases = [
        ("a glow", vec![bright()], vec![]),
        ("a small glow", vec![bright()], vec![small()]),
        ("a red shadow", vec![red()], vec![small()]),
        (
            "a masked shadow",
            vec![red(), bright()],
            vec![small(), window],
        ),
        ("a faded blur", vec![faded], vec![small()]),
        ("a blur", vec![soft], vec![small()]),
    ];
    for (label, extra, plain) in cases {
        for white in [0.0, 1.0] {
            for source in [plate, badge] {
                let own = frame(source);
                let mut stack = plain.clone();
                stack.extend(extra.clone());
                let at = |stack: &[kinewright_core::Effect], mix| {
                    let layers = [
                        Layer::picture(&ground, vec![]),
                        Layer::picture(&own, stack.to_vec()).moving(dip(mix, white)),
                    ];
                    drawn(&compositor, SIZE, &layers)
                };
                let first = at(&stack, 1.0);
                let worst = difference(&first, &at(&plain, 1.0));
                assert!(worst <= ONE_STEP, "{label}, first frame: {worst}");
                let input = picture(source, &stack);
                let colour = (0.5, f64::from(white));
                close(
                    &at(&stack, 0.5),
                    &picture_twin::dipped(&input, &stack, colour, BELOW),
                    &format!("{label}, half way from {white}"),
                );
            }
        }
    }
}

/// A shot with light in it dips without its halo turning to a white patch.
#[test]
fn a_dip_of_a_shot_shows_its_light_as_it_is() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 36);
    let black = || Layer::picture(&flat(size, [0.0; 3]), vec![]);
    let shot = || Layer::shot(vec![Layer::picture(&block(size), vec![far_glow()])], vec![]);
    let whole = drawn(&compositor, size, &[black(), shot()]);
    let half = drawn(&compositor, size, &[black(), shot().moving(dip(0.5, 0.0))]);
    for (half, whole) in half.pixels.chunks(4).zip(whole.pixels.chunks(4)) {
        for channel in 0..3 {
            let (half, expected) = (half[channel], whole[channel] / 2.0);
            assert!(
                (half - expected).abs() <= TOLERANCE,
                "{half} for {expected}"
            );
        }
    }
}

#[test]
fn dipping_an_adjustment_preserves_the_coverage_of_the_glow_below_it() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 36);
    let light = || Layer::picture(&block(size), vec![far_glow()]);
    let plate = flat(size, [0.2; 3]);
    let behind = || Layer::picture(&plate, vec![]);
    let reference = drawn(
        &compositor,
        size,
        &[behind(), Layer::shot(vec![light()], vec![])],
    );
    for mix in [0.5, 1.0] {
        for white in [0.0, 1.0] {
            let adjust = Layer::adjustment(&plate, vec![]).moving(dip(mix, white));
            let shot = Layer::shot(vec![light(), adjust], vec![]);
            let faded = drawn(&compositor, size, &[behind(), shot]);
            let mut halo = 0;
            for (i, (original, pixel)) in reference
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(faded.pixels.as_chunks::<4>().0)
                .enumerate()
            {
                let (x, y) = (i % 64, i / 64);
                let expected = if (20..44).contains(&x) && (10..26).contains(&y) {
                    original[0] * (1.0 - mix) + white * mix
                } else if original[0] >= 0.21 {
                    halo += 1;
                    0.2 + (original[0] - 0.2) * (1.0 - mix)
                } else {
                    continue;
                };
                assert!(
                    (pixel[0] - expected).abs() < TOLERANCE,
                    "dip {mix} to {white} at {x},{y}: {} for {expected}",
                    pixel[0]
                );
            }
            assert!(halo > 10);
        }
    }
}

#[test]
fn a_transparent_part_of_a_soft_mask_can_receive_a_shadow_during_a_dip() {
    let Some(compositor) = compositor() else {
        return;
    };
    let white = frame(|_| [1.0; 4]);
    let half = frame(|[x, _]| {
        let alpha = match x {
            ..144 => 1.0,
            155 => 0.5,
            _ => 0.0,
        };
        [0.0, 0.0, 0.0, alpha]
    });
    let window = effect(
        3,
        "mask",
        &[
            ("shape_token", 1),
            ("width_percent", 70),
            ("height_percent", 80),
            ("feather_percent", 40),
        ],
    );
    // The shadow at x = 156 comes from 27 pixels to the left. There the
    // image is opaque. At x = 156 it is clear but the mask is about half full.
    let cast = |id, colour| {
        effect(
            id,
            "drop_shadow",
            &[
                (colour, 255),
                ("opacity_percent", 50),
                ("distance_basis_points", 2_500),
                ("angle_centidegrees", 9_000),
                ("softness_basis_points", 0),
            ],
        )
    };
    let first = cast(13, "shadow_red");
    let second = cast(14, "shadow_blue");
    let backdrop = |effects, mix, x| {
        let layers = [
            Layer::picture(&white, vec![]),
            Layer::picture(&half, effects).moving(dip(mix, 0.0)),
        ];
        pixel(&drawn(&compositor, SIZE, &layers), x, 54)
    };
    let [through, ..] = backdrop(vec![window.clone()], 1.0, 156);
    assert!(
        (0.45..0.55).contains(&through),
        "background through mask {through}"
    );
    // Without a mask the whole rectangle starts black. The shadow's red
    // still fades in, just like the red in the rest of the picture.
    for mix in [1.0, 0.75, 0.5, 0.25] {
        let [red, ..] = backdrop(vec![first.clone()], mix, 156);
        assert!(
            (red - 0.5 * (1.0 - mix)).abs() <= ONE_STEP,
            "dip {mix}, red {red}"
        );
    }
    // At x = 155 the picture covers half the mask. Red falls behind
    // the picture, blue behind red. Together they block 75% of the light
    // from the white backdrop once the dip is over.
    for mut stack in [vec![], vec![window.clone()]] {
        let [clear, ..] = backdrop(stack.clone(), 1.0, 155);
        let uncovered = 1.0 - 0.5 * (1.0 - clear);
        stack.extend([first.clone(), second.clone()]);
        let [red, green, blue] = backdrop(stack, 0.5, 155);
        assert!(
            (green - 0.625 * clear).abs() <= ONE_STEP
                && (red - green - 0.25 * uncovered).abs() <= ONE_STEP
                && (blue - green - 0.125 * uncovered).abs() <= ONE_STEP,
            "before {clear}, stacked [{red}, {green}, {blue}]"
        );
    }
    let [red, green, blue] = backdrop(vec![window, first], 0.5, 156);
    // Halfway through the dip, a 50% shadow covers a quarter of the
    // exposed background. The same shadow contributes 25% red.
    assert!(
        (green - 0.75 * through).abs() <= ONE_STEP
            && (blue - green).abs() <= ONE_STEP
            && (red - green - 0.25).abs() <= ONE_STEP,
        "before {through}, halfway [{red}, {green}, {blue}]"
    );
}

#[test]
fn a_screen_key_retains_the_light_of_a_shot_as_it_dips() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 36);
    let red = sized(size, |[x, y]| {
        if (20..44).contains(&x) && (10..26).contains(&y) {
            [0.8, 0.0, 0.0, 1.0]
        } else {
            [0.0; 4]
        }
    });
    let shot = |effects| Layer::shot(vec![Layer::picture(&red, vec![far_glow()])], effects);
    let draw = |layer: Layer| {
        compositor
            .render_transparent(size, &[layer.drawn()], None)
            .unwrap()
            .image
    };
    let plain = draw(shot(vec![]));
    assert!(
        plain
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|p| p[0] > 0.02 && p[3] == 0.0)
    );
    for mix in [0.0, 0.001, 0.5, 1.0] {
        let key = green_screen();
        let keyed = draw(shot(vec![key.clone()]).moving(dip(mix, 1.0)));
        for (i, (base, pixel)) in plain
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .zip(keyed.pixels.as_chunks::<4>().0)
            .enumerate()
        {
            assert!(
                (pixel[3] - base[3]).abs() < TOLERANCE,
                "alpha at {i}, mix {mix}"
            );
            for channel in 0..3 {
                let want = base[channel] * (1.0 - mix) + base[3] * mix;
                assert!(
                    (pixel[channel] - want).abs() < TOLERANCE,
                    "pixel {i} mix {mix}: {} for {want}",
                    pixel[channel]
                );
            }
        }

        // On Multiply over white, a pure red halo leaves red alone and
        // darkens the other channels only as far as its light still reaches.
        let grade = effect(7, "primary_correction", &[("exposure_milli_stops", -1_000)]);
        let cover = shadow(&[("distance_basis_points", 0), ("softness_basis_points", 0)]);
        for (effects, brightness) in [
            (vec![key.clone()], 1.0),
            (vec![key.clone(), cover.clone()], 1.0),
            (vec![grade.clone(), key.clone()], 0.5),
            (vec![grade.clone(), key.clone(), cover], 0.5),
            (
                vec![grade, key, opacity(8, 50)],
                if mix > 0.0 { 0.5 } else { 0.25 },
            ),
        ] {
            let white = Layer::picture(&flat(size, [1.0; 3]), vec![]);
            let layer = shot(effects)
                .blend(BlendMode::Multiply)
                .moving(dip(mix, 1.0));
            let result = drawn(&compositor, size, &[white, layer]);
            for (base, pixel) in plain
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .zip(result.pixels.as_chunks::<4>().0)
            {
                if base[3] == 0.0 && base[0] > 0.02 {
                    let level = 1.0 - base[0] * brightness * (1.0 - mix);
                    assert!(
                        (pixel[0] - 1.0).abs() < TOLERANCE
                            && (pixel[1] - level).abs() < TOLERANCE
                            && (pixel[2] - level).abs() < TOLERANCE,
                        "red halo {base:?} at {mix}, brightness {brightness} over white: {pixel:?} for {level}"
                    );
                }
            }
        }
    }
}

fn green_screen() -> kinewright_core::Effect {
    effect(
        4,
        "chroma_key",
        &[
            ("method_token", 1),
            ("key_red", 0),
            ("key_green", 255),
            ("key_blue", 0),
        ],
    )
}

fn signed_halo() -> Layer {
    let size = (64, 36);
    let subject = sized(size, |[x, _]| {
        if x < 32 {
            [0.8, 0.0, 0.0, 1.0]
        } else {
            [0.0; 4]
        }
    });
    let grade = effect(
        7,
        "color_wheels",
        &[
            ("gain_master_thousandths", 0),
            ("lift_master_basis_points", -2000),
        ],
    );
    Layer::shot(
        vec![Layer::picture(&subject, vec![far_glow()])],
        vec![grade],
    )
}

#[test]
fn keyed_shot_keeps_signed_light_on_normal() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 36);
    let shot = |effects: Vec<kinewright_core::Effect>| {
        let mut layer = signed_halo();
        layer.effects.extend(effects);
        layer
    };
    let over_white = |effects| {
        drawn(
            &compositor,
            size,
            &[Layer::picture(&flat(size, [1.0; 3]), vec![]), shot(effects)],
        )
    };
    let graded = over_white(vec![]);
    let keyed = over_white(vec![green_screen()]);
    let staged = over_white(vec![
        green_screen(),
        shadow(&[("distance_basis_points", 0), ("softness_basis_points", 0)]),
    ]);
    let at = 4 * (18 * 64 + 32);
    assert!(graded.pixels[at] < 0.999);
    assert!(
        (keyed.pixels[at] - graded.pixels[at]).abs() < ONE_STEP,
        "signed light {} instead of {}",
        keyed.pixels[at],
        graded.pixels[at]
    );
    assert!(
        (staged.pixels[at] - graded.pixels[at]).abs() < ONE_STEP,
        "signed light through a shadow {} instead of {}",
        staged.pixels[at],
        graded.pixels[at]
    );
}

#[test]
fn keyed_shot_measures_the_brightened_colour_on_both_sides_of_coverage() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 36);
    let red = sized(size, |[x, _]| {
        [if x < 32 { 0.5 } else { 0.501 }, 0.0, 0.0, 0.5]
    });
    let shot = Layer::shot(
        vec![Layer::picture(
            &red,
            vec![glow(&[("threshold_percent", 100)])],
        )],
        vec![
            effect(7, "primary_correction", &[("exposure_milli_stops", 1_000)]),
            green_screen(),
        ],
    )
    .blend(BlendMode::Multiply);
    let result = drawn(
        &compositor,
        size,
        &[Layer::picture(&flat(size, [1.0; 3]), vec![]), shot],
    );
    let at = 4 * (18 * 64 + 31);
    for pixel in result.pixels[at..at + 8].as_chunks::<4>().0 {
        assert!(
            (pixel[0] - 1.0).abs() < TOLERANCE
                && pixel[1].abs() < TOLERANCE
                && pixel[2].abs() < TOLERANCE
                && (pixel[3] - 1.0).abs() < TOLERANCE,
            "bright red over white: {pixel:?}"
        );
    }
}

#[test]
fn keyed_shot_can_brighten_negative_light_from_a_nested_grade() {
    let Some(compositor) = compositor() else {
        return;
    };
    let size = (64, 36);
    let pixel = |staged| {
        let mut effects = vec![
            effect(
                11,
                "primary_correction",
                &[
                    ("contrast_percent", -100),
                    ("contrast_pivot_basis_points", 10_000),
                ],
            ),
            green_screen(),
        ];
        if staged {
            effects.push(shadow(&[
                ("distance_basis_points", 0),
                ("softness_basis_points", 0),
            ]));
        }
        let shot = Layer::shot(vec![signed_halo()], effects).blend(BlendMode::Add);
        let result = drawn(
            &compositor,
            size,
            &[Layer::picture(&flat(size, [0.0; 3]), vec![]), shot],
        );
        result.pixels[4 * (18 * 64 + 32)]
    };
    let direct = pixel(false);
    let staged = pixel(true);
    assert!(
        staged > 0.01 && (direct - staged).abs() < ONE_STEP,
        "direct {direct}, through shadow {staged}"
    );
}
