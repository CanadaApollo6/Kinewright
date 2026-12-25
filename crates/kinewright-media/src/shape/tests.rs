//! What a shape clip draws.
//!
//! Tolerances, chosen before the first run:
//!
//! - The drawn frame against the CPU reference: 1e-3 in linear light and two
//!   codes on the monitor, as for every other layer (`mo2_fixtures`).
//! - The CPU reference against the same shape filled in by counting points:
//!   0.06 of a pixel's coverage for 99 of 100 pixels an edge crosses, and 0.25
//!   at a sharp corner, which a distance rounds off.
//! - A 360p frame against the 4K one averaged down: 0.02 on average over the
//!   pixels an edge crosses, and 0.1 at the worst.

use kinewright_core::{
    AutomationCurve, BlendMode, Clip, ClipContent, Effect, Keyframe, KeyframeInterpolation,
    LineEnd, LinearRgbaImage, MatteChannel, SHAPE_CORNER_RADIUS, SHAPE_DRAWN, SHAPE_EFFECT,
    SHAPE_FILL, SHAPE_FILL_OPACITY, SHAPE_HEIGHT, SHAPE_OUTLINE, SHAPE_OUTLINE_WIDTH, SHAPE_WIDTH,
    ShapeKind, TimeCode, TrackId, TrackMatte,
};

use super::ShapeParams;
use crate::{
    compositor::params_for,
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{
        BLUE, GREY, H, ORANGE, W, adjustment, assert_r27, clip, document, document_sized, effect,
        matched, opacity, px, solid, with_transition, working as linear,
    },
    mo3_fixtures::{ONE_STEP, difference, grouped, working},
    render::FrameRenderer,
    shape_reference,
    timeline::TransitionRenderParams,
};

const KINDS: [ShapeKind; 8] = [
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
            if width == 0 || (outline == 0 && kind.is_line()) {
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

/// A closed shape's edge as many short steps, made without the code under test:
/// each point and how far along the edge it is.
fn walk(kind: ShapeKind, size: [f64; 2], radius: f64) -> Vec<([f64; 2], f64)> {
    use std::f64::consts::{FRAC_PI_2, TAU};
    const STEPS: u32 = 400;
    let share = |step: u32| f64::from(step) / f64::from(STEPS);
    let [w, h] = size.map(|side| side / 2.0);
    let points: Vec<[f64; 2]> = match kind {
        ShapeKind::Ellipse => (0..STEPS)
            .map(|step| (share(step) * TAU).sin_cos())
            .map(|(sin, cos)| [w * sin, -h * cos])
            .collect(),
        ShapeKind::Rectangle => {
            // Each side and the round corner after it, from the top left.
            let quarter = STEPS / 4;
            let part = |corner: [f64; 2], turn: f64, from: [f64; 2]| {
                let half = quarter / 2;
                let ratio = move |step: u32| f64::from(step) / f64::from(half);
                let to = [
                    corner[0] + radius * turn.sin(),
                    corner[1] - radius * turn.cos(),
                ];
                let straight = (0..half).map(move |step| {
                    [0, 1].map(|axis| from[axis] + (to[axis] - from[axis]) * ratio(step))
                });
                let arc = (0..half).map(move |step| {
                    let (sin, cos) = (turn + FRAC_PI_2 * ratio(step)).sin_cos();
                    [corner[0] + radius * sin, corner[1] - radius * cos]
                });
                straight.chain(arc)
            };
            let (x, y) = (w - radius, h - radius);
            part([x, -y], 0.0, [-x, -h])
                .chain(part([x, y], FRAC_PI_2, [w, -y]))
                .chain(part([-x, y], 2.0 * FRAC_PI_2, [x, h]))
                .chain(part([-x, -y], 3.0 * FRAC_PI_2, [-w, y]))
                .collect()
        }
        ShapeKind::Polygon { sides: 4 } => {
            let corners = [[0.0, -h], [w, 0.0], [0.0, h], [-w, 0.0]];
            (0..STEPS)
                .map(|step| {
                    let from = (step * 4 / STEPS) as usize;
                    let at = share(step) * 4.0 - f64::from(step * 4 / STEPS);
                    let (from, to) = (corners[from], corners[(from + 1) % 4]);
                    [0, 1].map(|axis| from[axis] + (to[axis] - from[axis]) * at)
                })
                .collect()
        }
        _ => unreachable!("not walked"),
    };
    let mut along = 0.0;
    (0..points.len())
        .map(|index| {
            let (point, next) = (points[index], points[(index + 1) % points.len()]);
            let here = (point, along);
            along += (next[0] - point[0]).hypot(next[1] - point[1]);
            here
        })
        .collect()
}

/// How much of a pixel is outline and how much is fill, by counting points.
fn counted(edge: &[([f64; 2], f64)], pixel: [f64; 2], thickness: f64, drawn: f64) -> [f64; 2] {
    let (last, first) = (edge[edge.len() - 1], edge[0]);
    let whole = last.1 + (last.0[0] - first.0[0]).hypot(last.0[1] - first.0[1]);
    let middle = pixel.map(|at| at + 0.5);
    let gap = (edge.iter())
        .map(|(point, _)| (middle[0] - point[0]).hypot(middle[1] - point[1]))
        .fold(f64::INFINITY, f64::min);
    // One point is enough where no edge comes near.
    let points = if gap > thickness + 1.0 { 1 } else { 256 };
    let mut found = [0.0; 2];
    for index in 0..points {
        // No two of these share a row or a column, so an edge along either
        // crosses them one at a time.
        let across = (f64::from(index) + 0.5) / f64::from(points);
        let down = (f64::from(index) * 0.618_033_988_75 + 0.5).fract();
        let p = [pixel[0] + across, pixel[1] + down];
        let mut inside = false;
        let mut nearest = (f64::INFINITY, 0.0);
        for (at, (a, along)) in edge.iter().enumerate() {
            let b = edge[(at + 1) % edge.len()].0;
            if (a[1] > p[1]) != (b[1] > p[1])
                && p[0] < (b[0] - a[0]) * (p[1] - a[1]) / (b[1] - a[1]) + a[0]
            {
                inside = !inside;
            }
            let side = [b[0] - a[0], b[1] - a[1]];
            let length = side[0].hypot(side[1]).max(1e-12);
            let at = ((p[0] - a[0]) * side[0] + (p[1] - a[1]) * side[1]) / length;
            let at = at.clamp(0.0, length);
            let on = [0, 1].map(|axis| a[axis] + side[axis] * at / length);
            let gap = (p[0] - on[0]).hypot(p[1] - on[1]);
            if gap < nearest.0 {
                nearest = (gap, along + at);
            }
        }
        if inside {
            let outlined = nearest.0 <= thickness && nearest.1 <= whole * drawn;
            found[usize::from(!outlined)] += 1.0 / f64::from(points);
        }
    }
    found
}

#[test]
fn the_reference_agrees_with_counting_points() {
    const SIZE: (u32, u32) = (72, 48);
    let origin = [36.0, 24.0];
    // Red outline, green fill: each is then its own channel's coverage.
    let colors = [
        ("fill_red", 0),
        ("fill_blue", 0),
        ("outline_green", 0),
        ("outline_blue", 0),
    ];
    for (kind, width, height, radius, outline, drawn) in [
        (ShapeKind::Rectangle, 9_100, 6_300, 1_700, 900, 10_000),
        (ShapeKind::Rectangle, 9_100, 6_300, 1_700, 900, 6_100),
        (ShapeKind::Rectangle, 8_700, 8_700, 4_350, 700, 7_300),
        (ShapeKind::Ellipse, 11_300, 6_700, 0, 800, 10_000),
        (ShapeKind::Ellipse, 11_300, 6_700, 0, 800, 3_300),
        (ShapeKind::Ellipse, 13_000, 2_600, 0, 300, 8_200),
        (
            ShapeKind::Polygon { sides: 4 },
            11_300,
            8_300,
            0,
            900,
            10_000,
        ),
        (
            ShapeKind::Polygon { sides: 4 },
            11_300,
            8_300,
            0,
            900,
            5_600,
        ),
    ] {
        let parameters: Vec<_> = [
            (SHAPE_WIDTH, width),
            (SHAPE_HEIGHT, height),
            (SHAPE_CORNER_RADIUS, radius),
            (SHAPE_OUTLINE_WIDTH, outline),
            (SHAPE_DRAWN, drawn),
        ]
        .into_iter()
        .chain(colors)
        .collect();
        let effects = [effect(1, SHAPE_EFFECT, &parameters)];
        let mut layer = params_for(&effects, TransitionRenderParams::default());
        layer.frame_aspect = 48.0 / 72.0;
        let drawn_as = ShapeParams::new(kind, &effects, &layer, SIZE);
        let pixels = |value: i64| f64::from(i32::try_from(value).unwrap()) * 48.0 / 10_000.0;
        let edge = walk(kind, [pixels(width), pixels(height)], pixels(radius));
        let (mut crossed, mut off, mut worst) = (0, 0, 0.0_f64);
        for y in 0..48_u32 {
            for x in 0..72_u32 {
                let corner = [f64::from(x) - origin[0], f64::from(y) - origin[1]];
                let share = f64::from(i32::try_from(drawn).unwrap()) / 10_000.0;
                let expected = counted(&edge, corner, pixels(outline), share);
                let [red, green, _, alpha] =
                    shape_reference::color(&drawn_as, [x as usize, y as usize]).map(f64::from);
                let error = [red * alpha - expected[0], green * alpha - expected[1]]
                    .into_iter()
                    .fold(0.0, |worst: f64, error| worst.max(error.abs()));
                worst = worst.max(error);
                if expected.iter().any(|share| *share > 0.0 && *share < 1.0) {
                    crossed += 1;
                    off += u32::from(error > 0.06);
                }
            }
        }
        let label = format!("{kind:?} {width} by {height} drawn {drawn}");
        println!("SHAPE_COUNTED {label};crossed={crossed};off={off};worst={worst:.3}");
        assert!(worst <= 0.25, "{label}: {worst}");
        assert!(off * 100 <= crossed, "{label}: {off} of {crossed}");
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
