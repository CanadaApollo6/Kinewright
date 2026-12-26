//! Blur, glow and drop shadow, against a CPU reference that works them out
//! from their definitions (`compositor::picture_twin`), and against the rules a
//! person relies on: light is neither made nor lost, a picture without these
//! effects is not touched, a shot looks like its layers, and every resolution
//! looks the same.

use std::sync::Arc;

use half::f16;
use kinewright_core::{
    AutomationCurve, BlendMode, Clip, Effect, Keyframe, KeyframeInterpolation, LinearRgbaImage,
    TimeCode, TitlePosition,
};

use crate::{
    compositor::{
        Compositor, CompositorLayer, GpuContext, LayerMode, LayerRole,
        picture_twin::{self, Picture},
    },
    frame::WorkingFrame,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{
        BLUE, GREY, H, ORANGE, W, adjustment, document, effect, opacity, px, solid, title_clip,
        with_transition,
    },
    mo3_fixtures::{ONE_STEP, difference, grouped, working},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    timeline::TransitionRenderParams,
};

mod layers;
mod light;
mod limits;
mod order;
mod review;

const SIZE: (u32, u32) = (192, 108);
const WIDTH: usize = SIZE.0 as usize;
const HEIGHT: usize = SIZE.1 as usize;
const BELOW: [f64; 3] = [0.18, 0.2, 0.4];

type Values<'a> = &'a [(&'a str, i64)];

fn blur(values: Values) -> Effect {
    effect(11, "gaussian_blur", values)
}

fn glow(values: Values) -> Effect {
    effect(12, "glow", values)
}

fn shadow(values: Values) -> Effect {
    effect(13, "drop_shadow", values)
}

/// A picture's premultiplied colour at each texel.
type Texels = fn([i64; 2]) -> [f64; 4];

/// An opaque picture with slopes, hard edges and a lamp brighter than white.
fn plate([x, y]: [i64; 2]) -> [f64; 4] {
    #[allow(clippy::cast_precision_loss)]
    let (across, down) = (x as f64 / WIDTH as f64, y as f64 / HEIGHT as f64);
    let bar = f64::from(u8::from((x / 12) % 2 == 0 && y > 60));
    let lamp = if (x - 60).pow(2) + (y - 30).pow(2) < 80 {
        4.0
    } else {
        0.0
    };
    [
        0.1 + 0.5 * across + lamp,
        0.05 + 0.6 * bar + 0.8 * lamp,
        0.7 * (1.0 - down) + 0.3 * lamp,
        1.0,
    ]
}

/// A bright shape with a soft edge and a hole, clear around it.
fn badge([x, y]: [i64; 2]) -> [f64; 4] {
    #[allow(clippy::cast_precision_loss)]
    let from = |cx: f64, cy: f64| (x as f64 + 0.5 - cx).hypot(y as f64 + 0.5 - cy);
    let (out, hole) = (from(90.0, 52.0), from(100.0, 50.0));
    let there = ((30.0 - out) / 4.0).clamp(0.0, 1.0) * ((hole - 8.0) / 2.0).clamp(0.0, 1.0);
    [0.9 * there, 0.5 * there, 0.1 * there, there]
}

/// The picture, with room around it for all that these effects cast.
fn picture(texel: Texels, stack: &[Effect]) -> Picture {
    #[allow(clippy::cast_possible_wrap)]
    let inside =
        |[x, y]: [i64; 2]| (0..WIDTH as i64).contains(&x) && (0..HEIGHT as i64).contains(&y);
    Picture::new([WIDTH, HEIGHT], picture_twin::reach(stack, HEIGHT), |at| {
        if inside(at) { texel(at) } else { [0.0; 4] }
    })
}

#[allow(clippy::cast_possible_truncation, clippy::cast_possible_wrap)]
fn frame(texel: impl Fn([i64; 2]) -> [f64; 4]) -> WorkingFrame {
    let pixels = (0..HEIGHT as i64)
        .flat_map(|y| (0..WIDTH as i64).map(move |x| [x, y]))
        .flat_map(|at| {
            let [r, g, b, a] = texel(at);
            let straight = if a > 0.0 {
                [r / a, g / a, b / a]
            } else {
                [0.0; 3]
            };
            [straight[0], straight[1], straight[2], a]
        })
        .map(f16::from_f64)
        .collect();
    WorkingFrame {
        width: SIZE.0,
        height: SIZE.1,
        pixels: Arc::new(pixels),
    }
}

fn layer<'a>(
    frame: &'a WorkingFrame,
    effects: &'a [Effect],
    role: LayerRole,
) -> CompositorLayer<'a, WorkingFrame> {
    CompositorLayer {
        frame,
        effects,
        transition: TransitionRenderParams::default(),
        mode: LayerMode {
            blend: BlendMode::Normal,
            role,
        },
    }
}

fn render(
    compositor: &Compositor,
    below: &WorkingFrame,
    top: CompositorLayer<'_, WorkingFrame>,
) -> LinearRgbaImage {
    let layers = [layer(below, &[], LayerRole::Pixels), top];
    #[allow(clippy::cast_possible_truncation)]
    compositor
        .render_working((WIDTH as u32, HEIGHT as u32), &layers)
        .expect("the frame renders")
}

fn compositor() -> Option<Compositor> {
    fixture_gpu_or_skip().map(Compositor::new)
}

/// Check one layer over a plain colour.
fn matches(compositor: &Compositor, source: Texels, stack: &[Effect], label: &str) {
    let ground = frame(|_| [BELOW[0], BELOW[1], BELOW[2], 1.0]);
    let own = frame(source);
    let actual = render(compositor, &ground, layer(&own, stack, LayerRole::Pixels));
    let own = picture_twin::layer(&picture(source, stack), stack);
    let expected = picture_twin::over(&own, stack, BELOW);
    close(&actual, &expected, label);
}

/// The stated tolerance: this much of white, or of the pixel's own value where
/// that is brighter. The brightest spot of a frame excuses nothing elsewhere.
const TOLERANCE: f32 = 4.0e-3;

fn close(actual: &LinearRgbaImage, expected: &LinearRgbaImage, label: &str) {
    assert_eq!(
        (actual.width, actual.height),
        (expected.width, expected.height)
    );
    let off = |a: f32, e: f32| (a - e).abs() / e.abs().max(1.0);
    let (at, worst) = (actual.pixels.iter().zip(&expected.pixels))
        .map(|(a, e)| off(*a, *e))
        .enumerate()
        .fold((0, 0.0_f32), |worst, it| {
            if it.1 > worst.1 || it.1.is_nan() {
                it
            } else {
                worst
            }
        });
    println!("PICTURE_MATCH {label}: {worst:.5}");
    let (pixel, width) = (at / 4, actual.width as usize);
    assert!(
        worst <= TOLERANCE,
        "{label}: channel {} at {},{}: {} instead of {}",
        at % 4,
        pixel % width,
        pixel / width,
        actual.pixels[at],
        expected.pixels[at]
    );
}

#[test]
fn a_blur_is_the_gaussian_it_says() {
    let Some(compositor) = compositor() else {
        return;
    };
    for radius in [20, 60, 100, 250, 700, 1_000, 2_500] {
        let one = [blur(&[("radius_basis_points", radius)])];
        matches(&compositor, plate, &one, &format!("blur {radius}"));
        let faded = [blur(&[("radius_basis_points", radius), ("edge_token", 1)])];
        matches(&compositor, badge, &faded, &format!("faded blur {radius}"));
    }
    let across = [blur(&[
        ("radius_basis_points", 900),
        ("vertical_percent", 0),
    ])];
    matches(&compositor, plate, &across, "across only");
    let uneven = [blur(&[
        ("radius_basis_points", 1_200),
        ("horizontal_percent", 15),
    ])];
    matches(&compositor, plate, &uneven, "mostly down");
    let twice = [
        blur(&[("radius_basis_points", 300)]),
        blur(&[("radius_basis_points", 400)]),
    ];
    matches(&compositor, plate, &twice, "two blurs");
}

#[test]
fn a_glow_and_a_shadow_are_the_ones_they_say() {
    let Some(compositor) = compositor() else {
        return;
    };
    for radius in [0, 60, 300, 1_000, 2_500] {
        let one = [glow(&[("radius_basis_points", radius)])];
        matches(&compositor, badge, &one, &format!("glow {radius}"));
        matches(&compositor, plate, &one, &format!("lamp glow {radius}"));
        let cast = [shadow(&[
            ("softness_basis_points", radius),
            ("distance_basis_points", 700),
            ("angle_centidegrees", 12_000),
            ("opacity_percent", 80),
            ("shadow_blue", 120),
        ])];
        matches(&compositor, badge, &cast, &format!("shadow {radius}"));
    }
    let tinted = [glow(&[
        ("threshold_percent", 20),
        ("strength_percent", 250),
        ("tint_percent", 70),
        ("tint_red", 40),
        ("tint_green", 120),
    ])];
    matches(&compositor, badge, &tinted, "a tinted glow");
    let all = [
        shadow(&[("distance_basis_points", 900)]),
        blur(&[("radius_basis_points", 200), ("edge_token", 1)]),
        glow(&[("strength_percent", 60)]),
        shadow(&[("shadow_red", 200), ("angle_centidegrees", -4_500)]),
        glow(&[("radius_basis_points", 1_200)]),
    ];
    matches(&compositor, badge, &all, "all of them");
}

/// The stated order: the blur is in the layer's own space, and a halo comes
/// from the shape that transform, crop and mask leave.
#[test]
fn every_effect_has_its_place_in_the_order() {
    let Some(compositor) = compositor() else {
        return;
    };
    let transform = |values: Values| effect(1, "transform", values);
    let half = || {
        transform(&[
            ("scale_percent", 60),
            ("x_percent", 12),
            ("rotation_centidegrees", 3_000),
        ])
    };
    let cropped = || effect(2, "crop", &[("left_percent", 30), ("top_percent", 25)]);
    let masked = || {
        effect(
            3,
            "mask",
            &[
                ("shape_token", 2),
                ("width_percent", 50),
                ("height_percent", 60),
                ("feather_percent", 40),
            ],
        )
    };
    let soft = || blur(&[("radius_basis_points", 500)]);
    let faded = || blur(&[("radius_basis_points", 500), ("edge_token", 1)]);
    let cast = || {
        shadow(&[
            ("distance_basis_points", 600),
            ("softness_basis_points", 400),
        ])
    };
    let lit = || glow(&[("threshold_percent", 30), ("radius_basis_points", 600)]);
    let cases: [(&str, Texels, Vec<Effect>); 10] = [
        ("crop, repeated edge", plate, vec![soft(), cropped()]),
        ("crop, faded edge", plate, vec![faded(), cropped()]),
        ("mask", plate, vec![soft(), masked()]),
        ("mask, faded edge", plate, vec![masked(), faded()]),
        ("crop and shadow", plate, vec![cast(), cropped()]),
        ("mask and halos", plate, vec![cast(), lit(), masked()]),
        ("a turned blur", badge, vec![faded(), half()]),
        ("a turned layer's halos", badge, vec![cast(), lit(), half()]),
        (
            "everything",
            badge,
            vec![faded(), half(), cast(), lit(), masked()],
        ),
        ("opacity", badge, vec![cast(), lit(), opacity(4, 40)]),
    ];
    for (label, source, stack) in cases {
        matches(&compositor, source, &stack, label);
    }
}

/// A layer partly or wholly outside the frame still casts into it.
#[test]
fn a_halo_reaches_into_the_frame_from_outside() {
    let Some(compositor) = compositor() else {
        return;
    };
    let ground = frame(|_| [BELOW[0], BELOW[1], BELOW[2], 1.0]);
    let whole = frame(|_| [0.8, 0.8, 0.8, 1.0]);
    let at = |x, stack: &[Effect]| {
        let mut stack = stack.to_vec();
        stack.push(effect(1, "transform", &[("x_percent", x)]));
        render(
            &compositor,
            &ground,
            layer(&whole, &stack, LayerRole::Pixels),
        )
    };
    let cast = |distance, angle| {
        shadow(&[
            ("distance_basis_points", distance),
            ("angle_centidegrees", angle),
            ("softness_basis_points", 0),
            ("opacity_percent", 100),
        ])
    };
    // The layer begins right of the frame and its shadow falls to the left,
    // a quarter of the height into it.
    let image = at(100, &[cast(2_500, -9_000)]);
    assert_eq!(px(&image, 191 - 30, 50), px(&at(100, &[]), 191 - 30, 50));
    assert_eq!(px(&image, 191 - 20, 50), [0.0; 3], "in the shadow");
    let lit = at(
        101,
        &[glow(&[
            ("radius_basis_points", 1_000),
            ("threshold_percent", 0),
        ])],
    );
    let ([near, ..], [far, ..]) = (px(&lit, 190, 50), px(&lit, 100, 50));
    assert!(near > far + 0.1, "{near} beside a glow, {far} away from it");
}

/// The matte cuts the layer, and the halo follows what is left of it.
#[test]
fn a_matte_shapes_the_shadow_and_does_not_cut_it() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let half = effect(1, "crop", &[("right_percent", 45)]);
    let matte = solid(3, BLUE, BlendMode::Normal, vec![half]);
    let cast = shadow(&[
        ("distance_basis_points", 2_000),
        ("angle_centidegrees", 9_000),
        ("softness_basis_points", 0),
        ("opacity_percent", 100),
    ]);
    let plate = solid(1, GREY, BlendMode::Normal, vec![]);
    let mut shaped = solid(2, ORANGE, BlendMode::Normal, vec![cast]);
    shaped.track_matte = Some(kinewright_core::TrackMatte {
        track: kinewright_core::TrackId(3),
        channel: kinewright_core::MatteChannel::Alpha,
        invert: false,
    });
    let image = working(
        &mut renderer,
        &document(vec![plate.clone(), shaped, matte]),
        4,
    );
    let bare = working(&mut renderer, &document(vec![plate]), 4);
    let edge = W * 55 / 100;
    let shadow = H * 20 / 100;
    assert!(px(&image, edge - 2, 40)[0] > 0.5, "the layer");
    assert_eq!(px(&image, edge + shadow - 2, 40), [0.0; 3], "its shadow");
    let clear = (edge + shadow + 2, 40);
    assert_eq!(px(&image, clear.0, clear.1), px(&bare, clear.0, clear.1));
}

#[test]
fn an_adjustment_changes_what_is_below_it() {
    let Some(compositor) = compositor() else {
        return;
    };
    let below = frame(plate);
    let masked = effect(
        3,
        "mask",
        &[
            ("shape_token", 1),
            ("width_percent", 40),
            ("height_percent", 50),
        ],
    );
    let soft = blur(&[("radius_basis_points", 800)]);
    let lit = glow(&[("radius_basis_points", 500), ("strength_percent", 50)]);
    for (label, stack) in [
        ("a blur below", vec![soft.clone()]),
        ("a glow below", vec![lit.clone()]),
        ("a masked blur below", vec![soft, masked]),
        ("half a glow below", vec![lit, opacity(4, 50)]),
    ] {
        let actual = render(
            &compositor,
            &below,
            layer(&below, &stack, LayerRole::Adjustment),
        );
        close(
            &actual,
            &picture_twin::adjustment(&picture(plate, &stack), &stack),
            label,
        );
    }
    // On an opaque picture there is nothing under which a shadow could show.
    let cast = [shadow(&[])];
    let actual = render(
        &compositor,
        &below,
        layer(&below, &cast, LayerRole::Adjustment),
    );
    let bare = render(
        &compositor,
        &below,
        layer(&below, &[], LayerRole::Adjustment),
    );
    assert_eq!(actual, bare);
}

/// The part a mask leaves out is the picture as it was, to the bit.
#[test]
fn a_masked_blur_leaves_the_rest_alone() {
    let Some(compositor) = compositor() else {
        return;
    };
    let below = frame(plate);
    let mask = [
        ("shape_token", 1),
        ("width_percent", 50),
        ("height_percent", 50),
    ];
    let stack = [
        blur(&[("radius_basis_points", 1_000)]),
        effect(3, "mask", &mask),
    ];
    let bare = render(
        &compositor,
        &below,
        layer(&below, &[], LayerRole::Adjustment),
    );
    for role in [LayerRole::Adjustment, LayerRole::Pixels] {
        let image = render(&compositor, &below, layer(&below, &stack, role));
        let mut changed = 0;
        for (index, (new, old)) in (image.pixels.chunks(4).zip(bare.pixels.chunks(4))).enumerate() {
            let (x, y) = (index % WIDTH, index / WIDTH);
            let inside = (WIDTH / 4..WIDTH * 3 / 4).contains(&x)
                && (HEIGHT / 4..HEIGHT * 3 / 4).contains(&y);
            if inside {
                changed += usize::from(new != old);
            } else {
                assert_eq!(new, old, "{role:?} at {x},{y}");
            }
        }
        assert!(
            changed > WIDTH * HEIGHT / 8,
            "{role:?} blurs inside the mask"
        );
    }
}

#[test]
fn a_blur_makes_and_loses_no_light() {
    let Some(compositor) = compositor() else {
        return;
    };
    let black = frame(|_| [0.0, 0.0, 0.0, 1.0]);
    let sum = |image: &LinearRgbaImage| {
        let mut sums = [0.0_f64; 3];
        for pixel in image.pixels.chunks(4) {
            for (sum, value) in sums.iter_mut().zip(pixel) {
                *sum += f64::from(*value);
            }
        }
        sums
    };
    for radius in [10, 100, 430, 1_000, 2_500] {
        // A flat field stays flat, to one step of the frame's own format.
        let flat = frame(|_| [0.18, 0.5, 2.0, 1.0]);
        let stack = [blur(&[("radius_basis_points", radius)])];
        let image = render(&compositor, &black, layer(&flat, &stack, LayerRole::Pixels));
        for pixel in image.pixels.chunks(4) {
            for (value, expected) in pixel.iter().zip([0.18, 0.5, 2.0]) {
                assert!(
                    (value - expected).abs() <= expected * 2.0 * ONE_STEP,
                    "radius {radius}: {value} instead of {expected}"
                );
            }
        }
        if radius > 1_000 {
            continue;
        }
        // Small enough that all of it stays in the frame.
        let spot = frame(|[x, y]| {
            let there = f64::from(u8::from((86..106).contains(&x) && (48..60).contains(&y)));
            [3.0 * there, 0.5 * there, 0.02 * there, there]
        });
        let faded = [blur(&[("radius_basis_points", radius), ("edge_token", 1)])];
        let bare = sum(&render(
            &compositor,
            &black,
            layer(&spot, &[], LayerRole::Pixels),
        ));
        let soft = sum(&render(
            &compositor,
            &black,
            layer(&spot, &faded, LayerRole::Pixels),
        ));
        let added = [glow(&[
            ("radius_basis_points", radius),
            ("threshold_percent", 0),
        ])];
        let lit = sum(&render(
            &compositor,
            &black,
            layer(&spot, &added, LayerRole::Pixels),
        ));
        for channel in 0..3 {
            let (blurred, glowing) = (soft[channel] / bare[channel], lit[channel] / bare[channel]);
            println!("PICTURE_LIGHT radius {radius}: blur {blurred:.5}, glow {glowing:.5}");
            assert!((blurred - 1.0).abs() < 3.0e-3, "radius {radius}: {blurred}");
            assert!((glowing - 2.0).abs() < 6.0e-3, "radius {radius}: {glowing}");
        }
    }
}

fn title(effects: Vec<Effect>) -> Clip {
    title_clip(2, TitlePosition::Center, effects)
}

/// A shot looks like its layers did, light around a glow included.
#[test]
fn a_shot_shows_the_effects_of_its_layers() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let halos = || {
        vec![
            blur(&[("radius_basis_points", 100), ("edge_token", 1)]),
            glow(&[("threshold_percent", 10), ("radius_basis_points", 800)]),
            shadow(&[("distance_basis_points", 400)]),
        ]
    };
    let below = || solid(1, GREY, BlendMode::Normal, vec![]);
    let faint = || solid(3, BLUE, BlendMode::Normal, vec![opacity(5, 30)]);
    for (label, clips, inside) in [
        ("a title", vec![below(), title(halos())], vec![2]),
        (
            "under a layer",
            vec![below(), title(halos()), faint()],
            vec![2, 3],
        ),
        (
            "in a crossfade",
            vec![below(), with_transition(title(halos()), "crossfade", 9)],
            vec![2],
        ),
        (
            "with all of it",
            vec![below(), title(halos()), faint()],
            vec![1, 2, 3],
        ),
    ] {
        let flat = document(clips);
        let expected = working(&mut renderer, &flat, 4);
        let shot = grouped(&flat, 1, &inside);
        let actual = working(&mut renderer, &shot, 4);
        let worst = difference(&actual, &expected);
        println!("PICTURE_SHOT {label}: {worst}");
        assert!(worst <= 3.0 * ONE_STEP, "{label}: {worst}");
        let shown = crate::mo3_fixtures::shot_clip(&mut shot.clone(), 1).id.0;
        let nested = working(&mut renderer, &grouped(&shot, 2, &[shown]), 4);
        assert!(
            difference(&nested, &expected) <= 4.0 * ONE_STEP,
            "{label}, nested"
        );
    }
    // An adjustment inside the shot sees the light of the layer below it.
    let soft = adjustment(4, BlendMode::Normal, vec![blur(&[("edge_token", 1)])]);
    let flat = document(vec![title(halos()), soft.clone()]);
    let shot = grouped(&flat, 1, &[2, 4]);
    let bare = document(vec![title(halos())]);
    let actual = working(&mut renderer, &shot, 4);
    assert!(difference(&actual, &working(&mut renderer, &flat, 4)) < 0.02);
    assert!(difference(&actual, &working(&mut renderer, &bare, 4)) > 0.02);
}

/// Version review looks at a title or card within these bounds, so nothing of
/// its blur, glow or shadow may fall outside them.
#[test]
fn review_bounds_hold_all_that_a_graphic_draws() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let small = || {
        effect(
            1,
            "transform",
            &[
                ("scale_percent", 50),
                ("x_percent", -10),
                ("rotation_centidegrees", 2_000),
            ],
        )
    };
    let plate = || solid(1, GREY, BlendMode::Normal, vec![]);
    let bare = working(&mut renderer, &document(vec![plate()]), 4);
    let bounds_of = |effects: Vec<Effect>| {
        let clip = title(effects);
        let project = document(vec![plate(), clip.clone()]);
        let words = clip.content.title().expect("a title");
        let layout = kinewright_core::title_layout(words, (W, H)).expect("a layout");
        let geometry = crate::review_geometry::review_overlay_geometry(
            &kinewright_core::Parents::of(project.timeline(), [&clip]),
            &clip,
            TimeCode(4),
            layout.visual_bounds,
            (W, H),
        );
        let crate::OverlayGeometry::Visible(bounds) = geometry.unwrap() else {
            panic!("the title is in view");
        };
        (project, bounds)
    };
    let (_, plain) = bounds_of(vec![small()]);
    for (label, extra) in [
        (
            "blur",
            blur(&[("radius_basis_points", 600), ("edge_token", 1)]),
        ),
        (
            "glow",
            glow(&[("threshold_percent", 0), ("radius_basis_points", 900)]),
        ),
        (
            "shadow",
            shadow(&[
                ("distance_basis_points", 2_000),
                ("angle_centidegrees", 9_000),
            ]),
        ),
    ] {
        let (project, bounds) = bounds_of(vec![small(), extra]);
        assert!(
            bounds.contains(plain) && bounds != plain,
            "{label}: {bounds:?}"
        );
        let image = working(&mut renderer, &project, 4);
        let mut outside = 0;
        for (index, (new, old)) in (image.pixels.chunks(4).zip(bare.pixels.chunks(4))).enumerate() {
            let index = i32::try_from(index).unwrap();
            let width = i32::try_from(W).unwrap();
            let (x, y) = (index % width, index / width);
            let inside = (bounds.left..bounds.right).contains(&x)
                && (bounds.top..bounds.bottom).contains(&y);
            let moved = (new.iter().zip(old)).any(|(new, old)| (new - old).abs() > 1.0e-3);
            outside += usize::from(moved && !inside);
        }
        assert_eq!(outside, 0, "{label}: pixels outside {bounds:?}");
    }
}

/// The live preview draws a smaller picture, and what is delivered a full one.
/// The effects keep their size and strength between them.
#[test]
fn every_resolution_looks_the_same() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut project = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        solid(
            2,
            ORANGE,
            BlendMode::Normal,
            vec![
                effect(1, "transform", &[("scale_percent", 40)]),
                blur(&[("radius_basis_points", 400), ("edge_token", 1)]),
                glow(&[("threshold_percent", 10), ("radius_basis_points", 1_500)]),
                shadow(&[
                    ("distance_basis_points", 1_200),
                    ("softness_basis_points", 800),
                ]),
            ],
        ),
    ]);
    project.resolution = (1_280, 720);
    let mut at = |width: u32| {
        let scale = RenderScale::Proxy { max_width: width };
        let size = scale.output_resolution(project.resolution);
        assert_eq!(size.0, width);
        renderer
            .render_working(&project, TimeCode(4), size, scale, DecodeStrategy::Seek)
            .expect("the frame renders")
    };
    let full = at(1_280);
    for width in [640, 320, 160] {
        let small = at(width);
        let step = full.width / width;
        let mut worst = 0.0_f32;
        for y in 0..small.height {
            for x in 0..small.width {
                let mut mean = [0.0_f32; 3];
                for (dx, dy) in (0..step).flat_map(|dx| (0..step).map(move |dy| (dx, dy))) {
                    for (mean, value) in
                        mean.iter_mut().zip(px(&full, x * step + dx, y * step + dy))
                    {
                        #[allow(clippy::cast_precision_loss)]
                        {
                            *mean += value / (step * step) as f32;
                        }
                    }
                }
                for (mean, value) in mean.iter().zip(px(&small, x, y)) {
                    worst = worst.max((mean - value).abs());
                }
            }
        }
        println!("PICTURE_SCALE {width} against 1280: {worst:.5}");
        // One pixel of the smallest covers 64 of the full size, whose mean is
        // not quite the colour at its middle.
        let most = if width == 160 { 0.02 } else { 0.01 };
        assert!(worst < most, "{width}: {worst}");
    }
}

/// Export draws its frames for the encoder and preview for the screen. With
/// keys on the effects, both show the same picture at every frame.
#[test]
fn an_export_shows_what_the_preview_shows() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let rising = |mut effect: Effect, name: &str, to: i64| {
        let keys = [(0, 0), (8, to)].map(|(at, value)| Keyframe {
            at: TimeCode(at),
            value,
            interpolation: KeyframeInterpolation::Linear,
            tangent_in: 0,
            tangent_out: 0,
        });
        let curve = AutomationCurve {
            keyframes: keys.to_vec(),
            motion: None,
        };
        effect.keyframes.insert(name.to_owned(), curve);
        effect
    };
    let project = document(vec![
        solid(1, GREY, BlendMode::Normal, vec![]),
        title(vec![
            rising(blur(&[("edge_token", 1)]), "radius_basis_points", 300),
            rising(glow(&[]), "strength_percent", 400),
            rising(shadow(&[]), "distance_basis_points", 2_000),
        ]),
    ]);
    project.validate().expect("a valid project");
    let (scale, strategy) = (RenderScale::FullResolution, DecodeStrategy::Seek);
    let mut seen = Vec::new();
    for at in [0, 3, 8].map(TimeCode) {
        let size = project.resolution;
        let preview = renderer
            .render(&project, at, size, scale, strategy)
            .expect("the preview renders");
        let export = renderer
            .render_delivery(&project, at, size, scale, strategy)
            .expect("the export's frame renders");
        let codes = export.rgba64le.as_chunks::<2>().0;
        assert_eq!(codes.len(), preview.rgba.len());
        for (code, shown) in codes.iter().zip(&*preview.rgba) {
            let (code, shown) = (u16::from_le_bytes(*code), i32::from(*shown) << 8);
            assert!((i32::from(code) - shown).abs() <= 256, "{code} vs {shown}");
        }
        assert!(!seen.contains(&preview.rgba), "nothing moved by {at:?}");
        seen.push(preview.rgba);
    }
}

/// A picture without these effects, or with ones that change nothing at this
/// frame, is drawn exactly as it was, and nothing is made for them.
#[test]
fn an_effect_that_does_nothing_costs_nothing() {
    let Some(compositor) = compositor() else {
        return;
    };
    let below = frame(plate);
    let own = frame(badge);
    let bare = render(&compositor, &below, layer(&own, &[], LayerRole::Pixels));
    let mut off = shadow(&[]);
    off.enabled = false;
    let idle = [
        blur(&[("radius_basis_points", 0)]),
        glow(&[("strength_percent", 0)]),
        shadow(&[("opacity_percent", 0)]),
        off,
    ];
    let image = render(&compositor, &below, layer(&own, &idle, LayerRole::Pixels));
    assert_eq!(image, bare);
    assert_eq!(compositor.picture_effect_pipelines(), [""; 0]);
    for stack in [[blur(&[])], [glow(&[])]] {
        let _ = render(&compositor, &below, layer(&own, &stack, LayerRole::Pixels));
    }
    // And nothing of it is left in a frame that comes after.
    assert_eq!(
        render(&compositor, &below, layer(&own, &[], LayerRole::Pixels)),
        bare
    );
}

/// What each effect costs at 1080p, small and large. Run it in a release build:
/// `cargo test --release -p kinewright-media --lib picture_fixtures::cost -- --ignored --nocapture`.
#[test]
#[ignore = "picture effects cost: cargo test --release -p kinewright-media --lib cost_of_each_effect -- --ignored --nocapture"]
fn cost_of_each_effect_at_full_size() {
    let software = std::env::var("KINEWRIGHT_PICTURE_BENCH_HARDWARE").is_err();
    let gpu = GpuContext::headless(software).expect("a GPU");
    println!("PICTURE_COST on {:?}", gpu.monitor_proof_metadata().adapter);
    let mut renderer = FrameRenderer::legacy_fixture(gpu);
    let mut frame_of = |blend: BlendMode, effects: Vec<Effect>| -> f64 {
        let mut own = title(effects);
        own.blend_mode = blend;
        let mut project = document(vec![solid(1, GREY, BlendMode::Normal, vec![]), own]);
        project.resolution = (1_920, 1_080);
        let started = std::time::Instant::now();
        let _ = working(&mut renderer, &project, 4);
        started.elapsed().as_secs_f64() * 1e3
    };
    // Whatever else the machine does only ever adds time.
    let fastest = |frame_of: &mut dyn FnMut(BlendMode, Vec<Effect>) -> f64,
                   blend: BlendMode,
                   effects: &[Effect]| {
        (0..13)
            .map(|_| frame_of(blend, effects.to_vec()))
            .skip(2)
            .fold(f64::INFINITY, f64::min)
    };
    // The renderer is warm by then, but nothing has made a glow yet.
    fastest(&mut frame_of, BlendMode::Normal, &[]);
    let first = frame_of(BlendMode::Normal, vec![glow(&[])]);
    let next = fastest(&mut frame_of, BlendMode::Normal, &[glow(&[])]);
    println!("PICTURE_COST first glowing frame: {first:.1} ms, later ones {next:.1} ms");
    // The machine's speed drifts, so each is held against plain frames drawn
    // just before and after it.
    let mut added = |label: &str, blend: BlendMode, effects: &[Effect]| {
        let before = fastest(&mut frame_of, BlendMode::Normal, &[]);
        let with = fastest(&mut frame_of, blend, effects);
        let after = fastest(&mut frame_of, BlendMode::Normal, &[]);
        let bare = f64::midpoint(before, after);
        println!("PICTURE_COST {label}: {:.1} ms on {bare:.1}", with - bare);
    };
    // Its only extra work is one copy of the frame and a blend in the shader.
    added("a copy of what is below", BlendMode::Lighten, &[]);
    for radius in [50, 200, 1_000, 2_500] {
        for (label, effect) in [
            ("blur", blur(&[("radius_basis_points", radius)])),
            (
                "faded blur",
                blur(&[("radius_basis_points", radius), ("edge_token", 1)]),
            ),
            ("glow", glow(&[("radius_basis_points", radius)])),
            ("shadow", shadow(&[("softness_basis_points", radius)])),
        ] {
            added(
                &format!("{label} at {radius}"),
                BlendMode::Normal,
                &[effect],
            );
        }
    }
}
