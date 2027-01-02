//! What a shape clip draws.
//!
//! Tolerances, chosen before the first run:
//!
//! - The drawn frame against the CPU reference: 1e-3 in linear light and two
//!   codes on the monitor, as for every other layer (`mo2_fixtures`).
//! - The CPU reference against the same shape filled in by counting points:
//!   0.06 of a pixel's coverage for 99 of 100 pixels an edge crosses, and 0.25
//!   at a sharp corner, which a distance rounds off.
//!   Counting is in `tests/counted.rs`, and holds for shapes that are turned,
//!   stretched unevenly and slanted.
//! - A 360p frame against the 4K one averaged down: 0.02 on average over the
//!   pixels an edge crosses, and 0.1 at the worst.

use kinewright_core::{
    AutomationCurve, BlendMode, Clip, ClipContent, Effect, Keyframe, KeyframeInterpolation,
    LineEnd, LinearRgbaImage, MatteChannel, SHAPE_CORNER_RADIUS, SHAPE_DRAWN, SHAPE_EFFECT,
    SHAPE_FILL, SHAPE_FILL_OPACITY, SHAPE_HEIGHT, SHAPE_OUTLINE, SHAPE_OUTLINE_WIDTH, SHAPE_WIDTH,
    ShapeKind, TimeCode, TrackId, TrackMatte,
};

mod counted;
mod reframe;
mod shader;

use super::ShapeParams;
use crate::{
    compositor::{CompositorInput, CompositorLayer, LayerMode, params_for, twin},
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{
        BLUE, GREY, H, ORANGE, W, adjustment, assert_r27, clip, document, document_sized, effect,
        matched, opacity, px, solid, with_transition, working as linear,
    },
    mo3_fixtures::{ONE_STEP, difference, grouped, working},
    render::FrameRenderer,
    timeline::TransitionRenderParams,
};

const KINDS: [ShapeKind; 9] = [
    ShapeKind::Rectangle,
    ShapeKind::Ellipse,
    ShapeKind::Polygon { sides: 3 },
    ShapeKind::Polygon { sides: 5 },
    ShapeKind::Polygon { sides: 12 },
    ShapeKind::ARROW,
    ShapeKind::Line {
        start: LineEnd::Arrow,
        end: LineEnd::Round,
    },
    ShapeKind::Line {
        start: LineEnd::Round,
        end: LineEnd::Flat,
    },
    ShapeKind::Line {
        start: LineEnd::Arrow,
        end: LineEnd::Arrow,
    },
];

fn renderer() -> Option<FrameRenderer> {
    fixture_gpu_or_skip().map(FrameRenderer::legacy_fixture)
}

/// Orange with a blue outline.
fn look(parameters: &[(&str, i64)]) -> Effect {
    let colors = (SHAPE_FILL.into_iter().zip(ORANGE)).chain(SHAPE_OUTLINE.into_iter().zip(BLUE));
    let colors: Vec<_> = (colors.map(|(name, value)| (name, i64::from(value))))
        .chain(parameters.iter().copied())
        .collect();
    effect(1, SHAPE_EFFECT, &colors)
}

fn shape(id: u64, kind: ShapeKind, look: Effect, others: Vec<Effect>) -> Clip {
    let effects = std::iter::once(look).chain(others).collect();
    clip(id, ClipContent::Shape(kind), BlendMode::Normal, effects)
}

fn plate() -> Clip {
    solid(1, GREY, BlendMode::Normal, vec![])
}

/// A look with every part of it in use.
fn rich(drawn: i64) -> Effect {
    look(&[
        (SHAPE_WIDTH, 9_000),
        (SHAPE_HEIGHT, 6_000),
        (SHAPE_CORNER_RADIUS, 900),
        (SHAPE_OUTLINE_WIDTH, 700),
        (SHAPE_FILL_OPACITY, 6_000),
        (SHAPE_DRAWN, drawn),
    ])
}

fn keyed(mut effect: Effect, name: &str, keys: [(i64, i64); 2]) -> Effect {
    let key = |(at, value)| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let curve = AutomationCurve {
        keyframes: keys.map(key).to_vec(),
        motion: None,
    };
    effect.keyframes.insert(name.to_owned(), curve);
    effect
}

fn turned() -> Effect {
    let place = [
        ("scale_x_percent", 130),
        ("scale_y_percent", 70),
        ("rotation_centidegrees", 3_300),
        ("x_basis_points", 730),
        ("y_basis_points", -410),
        ("anchor_x_basis_points", 3_000),
    ];
    effect(2, "transform", &place)
}

#[test]
fn every_shape_is_drawn_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    for kind in KINDS {
        for drawn in [0, 40, 3_700, 9_990, 10_000] {
            for others in [vec![], vec![turned()]] {
                let label = format!("{kind:?} drawn {drawn} turned {}", others.len());
                let frame = document(vec![plate(), shape(2, kind, rich(drawn), others)]);
                matched(&mut r, &frame, 4, &label);
            }
        }
    }
}

/// A white outline on black makes the rendered red channel its coverage.
/// The top of the ellipse straddles a pixel at the start of the outline.
#[test]
fn every_outline_starts_empty_and_ends_full() {
    let Some(mut r) = renderer() else {
        return;
    };
    let size = (1_000, 1_000);
    for kind in KINDS {
        // Ten pixels inside the top edge, or the middle of a line.
        let y = if kind.is_line() { 500 } else { 310 };
        for (drawn, expected) in [(10_000, 1.0), (0, 0.0)] {
            let look = effect(
                1,
                SHAPE_EFFECT,
                &[
                    (SHAPE_WIDTH, 2_000),
                    (SHAPE_HEIGHT, 4_000),
                    (SHAPE_OUTLINE_WIDTH, 200),
                    (SHAPE_FILL_OPACITY, 0),
                    (SHAPE_DRAWN, drawn),
                ],
            );
            let shift = effect(2, "transform", &[("x_basis_points", 1)]);
            let clip = shape(1, kind, look, vec![shift]);
            let layer = params_for(&clip.effects, TransitionRenderParams::default());
            let params = ShapeParams::new(kind, &clip.effects, &layer, size);
            let alpha = crate::shape_reference::color(&params, [500, y as usize])[3];
            let image = working(&mut r, &document_sized(size, vec![clip]), 4);
            let red = px(&image, 500, y)[0];
            assert!(
                (red - expected).abs() <= f32::EPSILON && (alpha - expected).abs() <= f32::EPSILON,
                "{kind:?} drawn {drawn} at (500, {y}): renderer {red}, reference {alpha}"
            );
            if drawn == 0 {
                assert!(
                    image.pixels.iter().step_by(4).all(|red| *red == 0.0),
                    "{kind:?}"
                );
            }
        }
    }
}

/// Sizes no pixel can hold, and ones past the frame.
#[test]
fn shapes_of_any_size_are_drawn_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    let empty = document(vec![plate()]);
    let nothing = working(&mut r, &empty, 4);
    for kind in KINDS {
        for (width, height, radius, outline) in [
            (30, 40, 0, 10),
            (9_000, 20, 500, 5),
            (20, 9_000, 0, 3_000),
            (100_000, 100_000, 50_000, 20_000),
            (6_000, 6_000, 50_000, 0),
            (8_000, 3_000, 1_500, 1_000),
            (0, 5_000, 100, 100),
            (5_000, 0, 100, 100),
            (100_000, 1, 0, 5),
            (100_000, 10, 50_000, 5),
            (1, 100_000, 0, 20_000),
        ] {
            let look = look(&[
                (SHAPE_WIDTH, width),
                (SHAPE_HEIGHT, height),
                (SHAPE_CORNER_RADIUS, radius),
                (SHAPE_OUTLINE_WIDTH, outline),
                (SHAPE_DRAWN, 6_200),
            ]);
            let label = format!("{kind:?} {width} by {height}, {radius}, {outline}");
            let frame = document(vec![plate(), shape(2, kind, look, vec![turned()])]);
            let image = matched(&mut r, &frame, 4, &label);
            let flat = if kind.is_line() { outline } else { height };
            if width == 0 || flat == 0 {
                assert_eq!(image, nothing, "{label}");
            }
        }
    }
}

#[test]
fn a_rectangle_covers_exactly_its_pixels() {
    let Some(mut r) = renderer() else {
        return;
    };
    // Half the frame's height each way, a border of four pixels.
    let size = [(SHAPE_WIDTH, 5_000), (SHAPE_HEIGHT, 5_000)];
    let border = (SHAPE_OUTLINE_WIDTH, 10_000 * 4 / i64::from(H) + 1);
    let look = look(&[size[0], size[1], border]);
    let frame = document(vec![plate(), shape(2, ShapeKind::Rectangle, look, vec![])]);
    let image = matched(&mut r, &frame, 4, "a square");
    let (left, top, across) = (W / 2 - H / 4, H / 4, H / 2);
    for (inset, color) in [(0, BLUE), (3, BLUE), (5, ORANGE)] {
        assert_r27(
            &px(&image, left + inset, H / 2),
            &linear(color),
            "from the left",
        );
        let below = px(&image, W / 2, top + across - 1 - inset);
        assert_r27(&below, &linear(color), "from below");
    }
    for (x, y) in [(left - 1, H / 2), (W / 2, top - 1), (left + across, top)] {
        assert_r27(&px(&image, x, y), &linear(GREY), "outside");
    }
}

#[test]
fn shapes_blend_fade_and_crop_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    let kind = ShapeKind::Polygon { sides: 6 };
    for blend in BlendMode::ALL {
        let mut clip = shape(2, kind, rich(10_000), vec![opacity(3, 70)]);
        clip.blend_mode = blend;
        let frame = document(vec![plate(), clip]);
        matched(&mut r, &frame, 4, &format!("{blend:?}"));
    }
    for transition in ["crossfade", "fade_from_white", "wipe_left", "push_left"] {
        let clip = shape(2, kind, rich(5_000), vec![turned()]);
        let frame = document(vec![plate(), with_transition(clip, transition, 9)]);
        for at in [2, 6] {
            matched(&mut r, &frame, at, &format!("{transition} at {at}"));
        }
    }
    let crop = effect(2, "crop", &[("left_percent", 30), ("bottom_percent", 25)]);
    let mask = [
        ("shape_token", 2),
        ("width_percent", 60),
        ("height_percent", 40),
        ("feather_percent", 30),
    ];
    let grade = effect(4, "primary_correction", &[("exposure_milli_stops", -900)]);
    let others = vec![crop, effect(3, "mask", &mask), grade];
    let frame = document(vec![plate(), shape(2, kind, rich(10_000), others)]);
    matched(&mut r, &frame, 4, "cropped, masked and graded");
}

/// Every kind of picture work a clip can carry also works on a shape.
#[test]
fn shapes_are_keyed_and_graded_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    let [red, green, blue] = BLUE.map(i64::from);
    let keyed = [
        ("key_red", red),
        ("key_green", green),
        ("key_blue", blue),
        ("threshold_percent", 20),
    ];
    let nodes = [
        effect(5, "chroma_key", &keyed),
        effect(5, "color_wheels", &[("gain_red_thousandths", 1_600)]),
        effect(5, "look_lut", &[("preset_token", 2)]),
    ];
    for kind in KINDS {
        let whole = document(vec![plate(), shape(2, kind, rich(10_000), vec![])]);
        let whole = working(&mut r, &whole, 4);
        for node in &nodes {
            let label = format!("{kind:?} with {}", node.name);
            let frame = document(vec![
                plate(),
                shape(2, kind, rich(10_000), vec![node.clone()]),
            ]);
            let image = matched(&mut r, &frame, 4, &label);
            assert!(difference(&image, &whole) > 0.02, "{label} did nothing");
        }
    }
}

#[test]
fn a_shape_is_a_track_matte_and_takes_one() {
    let Some(mut r) = renderer() else {
        return;
    };
    let round = || {
        let look = look(&[
            (SHAPE_WIDTH, 6_000),
            (SHAPE_HEIGHT, 6_000),
            (SHAPE_OUTLINE_WIDTH, 0),
        ]);
        shape(3, ShapeKind::Ellipse, look, vec![])
    };
    for channel in MatteChannel::ALL {
        for invert in [false, true] {
            let matte = Some(TrackMatte {
                track: TrackId(3),
                channel,
                invert,
            });
            let mut picture = solid(2, BLUE, BlendMode::Normal, vec![]);
            picture.track_matte = matte;
            let label = format!("{channel:?} inverted {invert}");
            let frame = document(vec![plate(), picture, round()]);
            let image = matched(&mut r, &frame, 4, &label);
            let corner = if invert { BLUE } else { GREY };
            assert_r27(&px(&image, 1, 1), &linear(corner), &label);

            let mut shaped = shape(2, ShapeKind::Rectangle, rich(10_000), vec![]);
            shaped.track_matte = matte;
            let frame = document(vec![plate(), shaped, round()]);
            matched(
                &mut r,
                &frame,
                4,
                &format!("a shape as the picture, {label}"),
            );
        }
    }
}

#[test]
fn a_shape_looks_the_same_inside_a_shot() {
    let Some(mut r) = renderer() else {
        return;
    };
    for kind in KINDS {
        let grade = effect(1, "primary_correction", &[("exposure_milli_stops", -500)]);
        let flat = document(vec![
            plate(),
            shape(2, kind, rich(7_000), vec![turned(), opacity(3, 80)]),
            adjustment(3, BlendMode::Normal, vec![grade]),
        ]);
        let expected = matched(&mut r, &flat, 4, "flat");
        let shot = grouped(&flat, 1, &[1, 2]);
        let inner = (shot.tracks.iter().flat_map(|track| &track.clips))
            .find(|clip| matches!(clip.content, ClipContent::Composite(_)))
            .expect("the shot is on the timeline");
        let nested = grouped(&shot, 2, &[inner.id.0]);
        let alone = grouped(&flat, 1, &[2]);
        for (label, frame) in [("shot", &shot), ("nested", &nested), ("alone", &alone)] {
            let worst = difference(&working(&mut r, frame, 4), &expected);
            assert!(worst <= 2.0 * ONE_STEP, "{kind:?} {label}: {worst}");
        }
    }
}

#[test]
fn an_arrow_draws_itself_from_its_keys() {
    let Some(mut r) = renderer() else {
        return;
    };
    let arrow = keyed(rich(10_000), SHAPE_DRAWN, [(0, 0), (8, 10_000)]);
    let frame = document(vec![plate(), shape(2, ShapeKind::ARROW, arrow, vec![])]);
    let mut reached = Vec::new();
    for at in 0..9 {
        let image = matched(&mut r, &frame, at, &format!("frame {at}"));
        let drawn = |x: &u32| px(&image, *x, H / 2)[2] > 2.0 * linear(GREY)[2];
        reached.push((0..W).rfind(drawn).unwrap_or(0));
    }
    assert_eq!(reached[0], 0);
    assert!(reached.is_sorted_by(|a, b| a < b), "{reached:?}");
    // Its tip ends where the line does.
    let end = W / 2 + H * 9_000 / 20_000;
    assert!(
        reached[8].abs_diff(end) <= 2,
        "{} against {end}",
        reached[8]
    );
}

/// The frame, averaged down by a whole number.
fn averaged(image: &LinearRgbaImage, by: u32) -> Vec<f32> {
    let (width, height) = (image.width / by, image.height / by);
    let mut sums = vec![0.0_f32; (width * height * 4) as usize];
    for (index, value) in image.pixels.iter().enumerate() {
        let index = u32::try_from(index).unwrap();
        let (pixel, channel) = (index / 4, index % 4);
        let (x, y) = (pixel % image.width / by, pixel / image.width / by);
        sums[((y * width + x) * 4 + channel) as usize] += value;
    }
    #[allow(clippy::cast_precision_loss, reason = "a small whole number")]
    let count = (by * by) as f32;
    sums.iter().map(|sum| sum / count).collect()
}

/// How many pixels are partly covered, and how many of those do not touch both
/// a covered one and an empty one.
fn soft_pixels(image: &LinearRgbaImage) -> (usize, usize) {
    let width = image.width as usize;
    let covered: Vec<f32> = image.pixels.iter().step_by(4).copied().collect();
    let soft = (width + 1..covered.len() - width - 1)
        .filter(|at| covered[*at] > 0.001 && covered[*at] < 0.999);
    let around = |at: usize| {
        [at - width, at, at + width]
            .into_iter()
            .flat_map(|row| row - 1..=row + 1)
    };
    let wide = |at: &usize| {
        !(around(*at).any(|at| covered[at] >= 0.999) && around(*at).any(|at| covered[at] <= 0.001))
    };
    (soft.clone().count(), soft.filter(wide).count())
}

/// White on black, so that a pixel's value is how much of it is covered.
#[test]
fn edges_are_smooth_at_4k_and_in_a_360p_preview() {
    let Some(mut r) = renderer() else {
        return;
    };
    for kind in KINDS {
        let white = |names: [&'static str; 3]| names.map(|name| (name, 255));
        let look: Vec<_> = [
            (SHAPE_WIDTH, 8_000),
            (SHAPE_HEIGHT, 6_000),
            (SHAPE_CORNER_RADIUS, 1_000),
            (SHAPE_OUTLINE_WIDTH, 500),
        ]
        .into_iter()
        .chain(white(SHAPE_FILL))
        .chain(white(SHAPE_OUTLINE))
        .collect();
        let tilt = effect(2, "transform", &[("rotation_centidegrees", 1_700)]);
        let clip = shape(1, kind, effect(1, SHAPE_EFFECT, &look), vec![tilt]);
        let [large, small] = [(3840, 2160), (640, 360)]
            .map(|size| working(&mut r, &document_sized(size, vec![clip.clone()]), 4));
        let expected = averaged(&large, 6);
        let mut edge = 0_u32;
        let (mut worst, mut sum) = (0.0_f32, 0.0_f32);
        for (small, large) in small.pixels.iter().zip(&expected).step_by(4) {
            if *large > 0.001 && *large < 0.999 {
                edge += 1;
                sum += (small - large).abs();
            }
            worst = worst.max((small - large).abs());
        }
        #[allow(clippy::cast_precision_loss, reason = "a few thousand")]
        let mean = sum / edge as f32;
        println!("SHAPE_EDGE {kind:?};pixels={edge};mean={mean:.4};worst={worst:.4}");
        assert!(edge > 500, "{kind:?}: {edge}");
        assert!(mean <= 0.02 && worst <= 0.1, "{kind:?}: {mean} {worst}");
        // An edge is one step wide at 4K too: a pixel it crosses touches both a
        // full one and an empty one, except at the few sharp corners.
        let (soft, wide) = soft_pixels(&large);
        println!("SHAPE_EDGE {kind:?} at 4K;pixels={soft};wider={wide}");
        assert!(
            soft > 3_000 && wide * 100 <= soft,
            "{kind:?}: {wide} of {soft}"
        );
    }
}

#[test]
fn a_new_raster_size_keeps_the_proportions() {
    let look = [rich(10_000)];
    let layer = params_for(&look, TransitionRenderParams::default());
    let [small, large] = [(640, 360), (3840, 2160)]
        .map(|size| ShapeParams::new(ShapeKind::Rectangle, &look, &layer, size));
    for (small, large) in small.sides.iter().zip(&large.sides) {
        assert!((small[2] * 6.0 - large[2]).abs() < 1e-2);
    }
    assert_eq!(small.fill, large.fill);
}

/// A shape in a stack of pictures that are linear already, or that are not.
struct Drawn<const LINEAR: bool>;

impl<const LINEAR: bool> CompositorInput for Drawn<LINEAR> {
    const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
    const BYTES_PER_PIXEL: u32 = 4;
    const LINEAR: bool = LINEAR;
    fn width(&self) -> u32 {
        W
    }
    fn height(&self) -> u32 {
        H
    }
    fn upload_bytes(&self) -> Vec<u8> {
        unreachable!("a shape has no picture")
    }
    fn shape(&self) -> Option<ShapeKind> {
        Some(ShapeKind::Ellipse)
    }
}

/// A shape's colours are linear whatever the pictures around it are.
#[test]
fn the_twin_never_decodes_a_shape() {
    fn drawn<const LINEAR: bool>() -> Vec<f32> {
        let layer = CompositorLayer {
            frame: &Drawn::<LINEAR>,
            effects: &[rich(10_000)],
            transition: TransitionRenderParams::default(),
            mode: LayerMode::NORMAL,
        };
        twin::render_working((W, H), &[layer], None).unwrap().pixels
    }
    assert_eq!(drawn::<false>(), drawn::<true>());
}

#[test]
fn a_carried_shape_draws_where_its_handles_are() {
    use kinewright_core::{ClipId, ParentLink, Parents};
    let mut child = shape(3, ShapeKind::Rectangle, rich(10_000), vec![turned()]);
    child.parent = Some(Box::new(ParentLink {
        clip: Some(ClipId(2)),
        ..ParentLink::default()
    }));
    let parent = solid(2, BLUE, BlendMode::Normal, vec![turned(), opacity(3, 0)]);
    let project = document(vec![plate(), parent, child]);
    let clip = project.clip(ClipId(3)).unwrap();
    let parents = Parents::of(project.timeline(), [clip]);
    let at = TimeCode(4);
    let params = crate::compositor::params_for_at(
        &clip.effects,
        crate::timeline::placed_render_params(&parents, clip, at),
        Some(at),
    );
    let coordinates =
        crate::review_geometry::layer_coordinates_at(&project, clip, at, (W, H)).unwrap();
    let rows = super::Inverse::of(&params, [W, H].map(f64::from)).0;
    for point in [[0.5, 0.5], [0.3, 0.7], [0.7, 0.6]] {
        let expected = coordinates(point);
        for (i, [a, b, shift]) in rows.into_iter().enumerate() {
            let measured = a * point[0] * f64::from(W) + b * point[1] * f64::from(H) + shift;
            let local = (expected[i] - 0.5) * f64::from([W, H][i]);
            assert!((measured - local).abs() < 1e-7, "axis {i} at {point:?}");
        }
    }
    if let Some(mut r) = renderer() {
        matched(&mut r, &project, at.0, "carried shape");
    }
}

/// Repeating or fading the distant canvas edge leaves the same ellipse.
#[test]
fn room_for_faded_edges_preserves_the_shape_inside_the_picture() {
    let Some(mut r) = renderer() else {
        return;
    };
    let card = |edge| {
        let blur = effect(
            2,
            "gaussian_blur",
            &[("edge_token", edge), ("radius_basis_points", 600)],
        );
        let ellipse = shape(
            2,
            ShapeKind::Ellipse,
            look(&[(SHAPE_WIDTH, 4400), (SHAPE_HEIGHT, 2600)]),
            vec![blur],
        );
        document(vec![plate(), ellipse])
    };
    let repeated = working(&mut r, &card(0), 4);
    let faded = working(&mut r, &card(1), 4);
    assert_r27(
        &px(&repeated, W / 2, H / 2),
        &linear(ORANGE),
        "ellipse centre",
    );
    let error = difference(&repeated, &faded);
    assert!(
        error <= 0.003,
        "the padded blur changed the ellipse by {error}"
    );
}

#[test]
fn a_pinned_shape_dips_over_the_layer_and_stops_at_its_edges() {
    let Some(mut r) = renderer() else { return };
    let pin = effect(
        2,
        "corner_pin",
        &[
            ("tl_x", 50_000),
            ("tr_x", 150_000),
            ("br_x", 150_000),
            ("bl_x", 50_000),
            ("tr_y", 70_000),
            ("br_y", 130_000),
        ],
    );
    let card = |size| {
        shape(
            2,
            ShapeKind::Rectangle,
            look(&[
                (SHAPE_WIDTH, size),
                (SHAPE_HEIGHT, size),
                (SHAPE_OUTLINE_WIDTH, 0),
            ]),
            vec![pin.clone()],
        )
    };
    let small = document(vec![
        plate(),
        with_transition(card(2_000), "fade_from_white", 9),
    ]);
    let image = working(&mut r, &small, 0);
    assert_r27(&px(&image, 50, 20), &[1.0; 3], "dip outside shape");
    assert_r27(&px(&image, 28, 44), &linear(GREY), "dip outside layer");
    let large = document(vec![plate(), card(20_000)]);
    let image = working(&mut r, &large, 0);
    assert_r27(&px(&image, 80, 44), &linear(ORANGE), "inside pin");
    assert_r27(&px(&image, 28, 44), &linear(GREY), "outside pin");
}

#[test]
fn a_corner_pin_moves_both_sharp_and_blurred_shapes() {
    let Some(mut r) = renderer() else { return };
    let square = look(&[
        (SHAPE_WIDTH, 5_000),
        (SHAPE_HEIGHT, 5_000),
        (SHAPE_OUTLINE_WIDTH, 0),
    ]);
    let pin = effect(
        2,
        "corner_pin",
        &[
            ("tl_x", 80_000),
            ("tr_x", 220_000),
            ("br_x", 240_000),
            ("bl_x", 60_000),
        ],
    );
    for blur in [None, Some(0), Some(1)] {
        let mut effects = vec![pin.clone()];
        effects.extend(blur.map(horizontal_blur));
        let layer = shape(2, ShapeKind::Rectangle, square.clone(), effects);
        let frame = document(vec![plate(), layer]);
        let image = working(&mut r, &frame, 4);
        assert_r27(
            &px(&image, 120, 44),
            &linear(ORANGE),
            "inside pinned square",
        );
        assert_r27(&px(&image, 80, 44), &linear(GREY), "old square centre");
        assert_r27(&px(&image, 120, 76), &linear(GREY), "below pinned square");
    }
}

#[test]
fn horizontal_blur_softens_only_the_vertical_sides_of_a_square() {
    let Some(mut r) = renderer() else {
        return;
    };
    let square = look(&[
        (SHAPE_WIDTH, 5_000),
        (SHAPE_HEIGHT, 5_000),
        (SHAPE_OUTLINE_WIDTH, 0),
    ]);
    let blur = effect(
        2,
        "gaussian_blur",
        &[
            ("radius_basis_points", 1_000),
            ("horizontal_percent", 100),
            ("vertical_percent", 0),
        ],
    );
    let frame = document(vec![
        plate(),
        shape(2, ShapeKind::Rectangle, square, vec![blur]),
    ]);
    let image = working(&mut r, &frame, 4);
    let grey = linear(GREY);
    let orange = linear(ORANGE);
    assert_r27(&px(&image, 80, 44), &orange, "square centre");
    // At sigma 4.4 the first pixel outside the right side gets about 45% fill.
    let fill = (px(&image, 102, 44)[0] - grey[0]) / (orange[0] - grey[0]);
    assert!((0.35..0.55).contains(&fill), "right edge fill {fill}");
    assert_r27(&px(&image, 80, 66), &grey, "below the square");
}

fn horizontal_blur(edge: i64) -> Effect {
    effect(
        4,
        "gaussian_blur",
        &[
            ("radius_basis_points", 150),
            ("horizontal_percent", 100),
            ("vertical_percent", 0),
            ("edge_token", edge),
        ],
    )
}

#[test]
fn a_rectangle_above_the_picture_casts_its_shadow_into_view() {
    let Some(mut r) = renderer() else {
        return;
    };
    let mut draw = |height, scale, edge: Option<i64>| {
        let rectangle = look(&[
            (SHAPE_WIDTH, 5_000),
            (SHAPE_HEIGHT, height),
            (SHAPE_OUTLINE_WIDTH, 0),
        ]);
        let mut effects: Vec<_> = edge.map(horizontal_blur).into_iter().collect();
        if scale != 100 {
            effects.push(effect(2, "transform", &[("scale_y_percent", scale)]));
        }
        effects.push(effect(
            3,
            "drop_shadow",
            &[
                ("distance_basis_points", 1_768),
                ("angle_centidegrees", 13_500),
                ("softness_basis_points", 0),
                ("opacity_percent", 100),
            ],
        ));
        let frame = document(vec![
            plate(),
            shape(2, ShapeKind::Rectangle, rectangle, effects),
        ]);
        let image = working(&mut r, &frame, 4);
        let label = format!("height {height}, Y scale {scale}%, blur edge {edge:?}");
        assert_r27(&px(&image, 97, 5), &linear(ORANGE), &label);
        // Both rectangles reach y = -44. The shadow here comes from (97, -6).
        assert_r27(&px(&image, 108, 5), &[0.0; 3], &label);
        assert_r27(&px(&image, 115, 5), &linear(GREY), &label);
        image
    };
    for edge in [None, Some(0), Some(1)] {
        let large = draw(20_000, 100, edge);
        let scaled = draw(10_000, 200, edge);
        let error = difference(&large, &scaled);
        assert!(error <= ONE_STEP, "blur edge {edge:?}: {error}");
    }
}

#[test]
fn a_parent_brings_the_blurred_rectangle_above_the_frame_into_view() {
    use kinewright_core::{ClipId, ParentLink};
    let Some(mut r) = renderer() else {
        return;
    };
    let parent = solid(
        2,
        BLUE,
        BlendMode::Normal,
        vec![effect(1, "transform", &[("y_percent", 25)]), opacity(2, 0)],
    );
    for edge in [0, 1] {
        let rectangle = look(&[(SHAPE_WIDTH, 5_000), (SHAPE_HEIGHT, 20_000)]);
        let mut child = shape(
            3,
            ShapeKind::Rectangle,
            rectangle,
            vec![horizontal_blur(edge)],
        );
        child.parent = Some(Box::new(ParentLink {
            clip: Some(ClipId(2)),
            ..ParentLink::default()
        }));
        let frame = document(vec![plate(), parent.clone(), child.clone()]);
        let image = working(&mut r, &frame, 4);
        assert_r27(&px(&image, 80, 5), &linear(ORANGE), "above the old frame");

        child
            .effects
            .push(effect(3, "crop", &[("top_percent", 25)]));
        let frame = document(vec![plate(), parent.clone(), child]);
        let image = working(&mut r, &frame, 4);
        assert_r27(&px(&image, 80, 43), &linear(GREY), "above the crop");
        assert_r27(&px(&image, 80, 44), &linear(ORANGE), "inside the crop");
    }
}

#[test]
fn a_blurred_rectangle_wider_than_a_texture_still_fills_the_frame() {
    let Some(mut r) = renderer() else {
        return;
    };
    let rectangle = look(&[(SHAPE_WIDTH, 100_000), (SHAPE_HEIGHT, 5_000)]);
    let effects = vec![
        effect(2, "transform", &[("scale_x_percent", 10)]),
        horizontal_blur(0),
    ];
    let wide = shape(2, ShapeKind::Rectangle, rectangle, effects);
    let image = working(
        &mut r,
        &document_sized((1_024, 1_024), vec![plate(), wide]),
        4,
    );
    for x in [20, 512, 1_003] {
        assert_r27(
            &px(&image, x, 512),
            &linear(ORANGE),
            "inside the wide rectangle",
        );
    }
    assert_r27(&px(&image, 512, 200), &linear(GREY), "above the rectangle");
}

#[test]
fn a_blur_reads_past_the_top_of_the_frame_before_the_shape_moves() {
    let Some(mut r) = renderer() else {
        return;
    };
    let mut pixel = |shift, y| {
        // The rectangle reaches two pixels above the frame before it moves.
        let rectangle = look(&[
            (SHAPE_WIDTH, 5_000),
            (SHAPE_HEIGHT, 10_455),
            (SHAPE_OUTLINE_WIDTH, 0),
        ]);
        let effects = vec![
            effect(2, "transform", &[("y_basis_points", shift)]),
            effect(3, "gaussian_blur", &[("radius_basis_points", 600)]),
        ];
        let card = shape(2, ShapeKind::Rectangle, rectangle, effects);
        let image = working(&mut r, &document(vec![plate(), card]), 4);
        px(&image, 80, y)[0]
    };
    let still = pixel(0, 0);
    let moved = pixel(1_250, 11);
    // The first row is 2.5 pixels inside the edge at sigma 2.64.
    let fill = (moved - linear(GREY)[0]) / (linear(ORANGE)[0] - linear(GREY)[0]);
    assert!((0.80..0.86).contains(&fill), "top row fill {fill}");
    assert!((still - moved).abs() <= ONE_STEP, "{still} vs {moved}");
}

fn crossing_frames(r: &mut FrameRenderer, effects: Vec<Effect>) -> [LinearRgbaImage; 3] {
    let rectangle = look(&[(SHAPE_OUTLINE_WIDTH, 0)]);
    let rectangle = keyed(rectangle, SHAPE_HEIGHT, [(3, 9_999), (5, 10_001)]);
    // Widths also use the short side. The frame is 18,181.82 bp wide.
    let rectangle = keyed(rectangle, SHAPE_WIDTH, [(3, 18_180), (5, 18_182)]);
    let card = shape(1, ShapeKind::Rectangle, rectangle, effects);
    let id = card.id;
    let frame = document(vec![card]);
    [3, 4, 5].map(|at| {
        r.render_isolated(&frame, id, TimeCode(at))
            .unwrap()
            .unwrap()
            .image
    })
}

fn alpha(image: &LinearRgbaImage, x: u32, y: u32) -> f32 {
    image.pixels[((y * image.width + x) * 4 + 3) as usize]
}

fn repeated_blur() -> Effect {
    effect(
        4,
        "gaussian_blur",
        &[("radius_basis_points", 600), ("edge_token", 0)],
    )
}

#[test]
fn a_blurred_shape_crosses_the_frame_edges_smoothly() {
    let Some(mut r) = renderer() else {
        return;
    };
    let edges = crossing_frames(&mut r, vec![repeated_blur()]).map(|image| {
        [(W / 2, 0), (W / 2, H - 1), (0, H / 2), (W - 1, H / 2)].map(|(x, y)| alpha(&image, x, y))
    });
    println!("SHAPE_BLUR top, bottom, left and right alpha {edges:?}");
    // A pixel half a texel inside a straight edge at sigma 2.64 gets
    // about 57.6% coverage. Each step moves the edge just 0.0044 texels.
    for pair in edges.windows(2) {
        for (a, b) in pair[0].into_iter().zip(pair[1]) {
            assert!((a - b).abs() <= 2.0 * ONE_STEP, "{a} to {b}");
        }
    }
    assert!(edges.iter().flatten().all(|a| (0.57..0.58).contains(a)));
}

#[test]
fn a_moved_blurred_shape_keeps_its_soft_edge_and_hard_crop() {
    let Some(mut r) = renderer() else {
        return;
    };
    let moved = effect(2, "transform", &[("y_basis_points", 1_250)]);
    let crop = effect(3, "crop", &[("bottom_percent", 25)]);
    for image in crossing_frames(&mut r, vec![moved, crop, repeated_blur()]) {
        // After the 11-pixel move the shape starts at 11 and the crop ends at 77.
        let at = |y| alpha(&image, W / 2, y);
        assert!((0.42..0.43).contains(&at(10)), "outside {}", at(10));
        assert!((0.57..0.58).contains(&at(11)), "inside {}", at(11));
        assert_r27(&[at(76), at(77)], &[1.0, 0.0], "crop");
    }
}

#[test]
fn a_blurred_shape_moves_smoothly_across_its_unblurred_axis() {
    let Some(mut r) = renderer() else {
        return;
    };
    // A 5.5-pixel move puts the top edge through the centre of row five.
    let moved = effect(2, "transform", &[("y_basis_points", 625)]);
    let frames = crossing_frames(&mut r, vec![moved, horizontal_blur(0)]);
    let top = frames.map(|image| alpha(&image, W / 2, 5));
    assert!(top.iter().all(|a| (0.49..0.51).contains(a)), "{top:?}");
}

#[test]
fn a_blurred_rectangle_keeps_its_sharp_sides_at_the_texture_limit() {
    let Some(gpu) = fixture_gpu_or_skip() else {
        return;
    };
    let width = gpu.device.limits().max_texture_dimension_2d;
    let mut r = FrameRenderer::legacy_fixture(gpu);
    // A 62-pixel rectangle has room for the filter on both sides, even
    // after a move. At 1% the horizontal deviation is just 0.03 pixels.
    let right_edge = |(edge, across, x, y)| {
        let rectangle = look(&[
            (SHAPE_WIDTH, 6_200),
            (SHAPE_HEIGHT, 5_000),
            (SHAPE_OUTLINE_WIDTH, 0),
        ]);
        let blur = effect(
            2,
            "gaussian_blur",
            &[
                ("radius_basis_points", 600),
                ("horizontal_percent", across),
                ("edge_token", edge),
            ],
        );
        let moved = effect(
            3,
            "transform",
            &[("x_basis_points", i64::from(x)), ("y_percent", y)],
        );
        let card = shape(1, ShapeKind::Rectangle, rectangle, vec![blur, moved]);
        let id = card.id;
        let frame = document_sized((width, 100), vec![card]);
        let image = r
            .render_isolated(&frame, id, TimeCode(4))
            .unwrap()
            .unwrap()
            .image;
        let centre = width / 2 + width * x / 10_000;
        [30, 31].map(|dx| alpha(&image, centre + dx, 50))
    };
    let edges = [(0, 0, 0, 0), (0, 0, 0, 1), (1, 0, 625, 0), (0, 1, 0, 0)].map(right_edge);
    println!(
        "SHAPE_BLUR width {width}, right edge still, down, right and lightly blurred {edges:?}"
    );
    for edge in edges {
        assert_r27(&edge, &[1.0, 0.0], "right edge");
    }
}
