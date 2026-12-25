//! Layer parenting: what layers that follow others render.
//!
//! Frames are compared with the CPU reference (`mo2_twin`) within the
//! tolerances the blend modes use. Where the parents put a layer is compared
//! with a slow reference in core's own tests.

use kinewright_core::{
    BlendMode, Clip, ClipId, Document, Effect, LinearRgbaImage, Operation, ParamValue, ParentLink,
    TimeCode, TitlePosition,
};

use crate::{
    gpu_test_support::fixture_gpu_or_skip,
    mo2_fixtures::{
        BLUE, GREY, ORANGE, adjustment, assert_r27, document, effect, matched, opacity, px, solid,
        title_clip, with_transition, working as linear,
    },
    mo3_fixtures::{ONE_STEP, difference, grouped, shot_clip, working},
    mo5_fixtures::{exports_as_it_previews, moving},
    render::{DecodeStrategy, FrameRenderer, RenderScale},
    timeline::{TimelineVisualLayer, visual_layers_at},
};

fn renderer() -> Option<FrameRenderer> {
    fixture_gpu_or_skip().map(FrameRenderer::legacy_fixture)
}

fn transform(parameters: &[(&str, i64)]) -> Effect {
    effect(1, "transform", parameters)
}

fn plate() -> Clip {
    solid(1, GREY, BlendMode::Normal, vec![])
}

fn block(id: u64, rgb: [u8; 3], parameters: &[(&str, i64)]) -> Clip {
    solid(id, rgb, BlendMode::Normal, vec![transform(parameters)])
}

/// Make a clip follow another one and stay where it is at the first frame.
fn follow(document: &mut Document, clip: u64, parent: u64) {
    let link = Operation::SetClipParent {
        clip: ClipId(clip),
        parent: Some(ClipId(parent)),
        keep_at: Some(TimeCode(0)),
        offset: None,
    };
    link.apply(document).expect("the clip follows");
    document.validate().expect("a valid document");
}

fn following(mut clip: Clip, parent: u64) -> Clip {
    clip.parent = Some(Box::new(ParentLink {
        clip: Some(ClipId(parent)),
        ..ParentLink::default()
    }));
    clip
}

/// Compare a frame with the CPU reference, where layers have slanted edges.
///
/// A pixel whose centre is within the rasterizer's 1/256 of an edge can fall on
/// either side, so a few may show what the reference has one pixel over.
/// Filtering has the same precision: up to a fiftieth of the contrast around it.
fn near(r: &mut FrameRenderer, document: &Document, at: i64, label: &str) -> LinearRgbaImage {
    const EDGES: usize = 60;
    let seen = working(r, document, at);
    let twin = r
        .twin_working(document, TimeCode(at), document.resolution)
        .unwrap_or_else(|error| panic!("{label}: twin {error}"));
    let [width, height] = [twin.width, twin.height].map(|side| side as usize);
    let mut edges = 0;
    for (index, (&got, &want)) in seen.pixels.iter().zip(&twin.pixels).enumerate() {
        if (got - want).abs() <= 1e-3 {
            continue;
        }
        let (x, y, channel) = (index / 4 % width, index / 4 / width, index % 4);
        let around = (y.saturating_sub(1)..(y + 2).min(height)).flat_map(|y| {
            (x.saturating_sub(1)..(x + 2).min(width)).map(move |x| (y * width + x) * 4 + channel)
        });
        let (low, high) = around.fold((want, want), |(low, high), at| {
            (low.min(twin.pixels[at]), high.max(twin.pixels[at]))
        });
        if (got - want).abs() <= (high - low) / 50.0 {
            continue;
        }
        assert!(
            (low - 1e-3..=high + 1e-3).contains(&got),
            "{label}: {x},{y} channel {channel}: {got}, not {want}"
        );
        edges += 1;
    }
    assert!(edges <= 3 * EDGES, "{label}: {edges} values off at edges");
    seen
}

const HAND: [u8; 3] = [0xE0, 0x30, 0x40];

/// An arm from the shoulder at 20% of the width: an upper arm, a forearm and a
/// hand, each following the one before. Only the upper arm has keys, and turns
/// a quarter anticlockwise.
fn arm() -> Document {
    let part = |id, rgb, left: i64, width: i64, height: i64| {
        block(
            id,
            rgb,
            &[
                ("anchor_x_basis_points", 0),
                ("x_percent", left),
                ("scale_x_percent", width),
                ("scale_y_percent", height),
            ],
        )
    };
    let mut upper = part(2, ORANGE, 20, 14, 14);
    let turn = std::mem::replace(&mut upper.effects[0], opacity(9, 100));
    upper.effects[0] = moving(turn, "rotation_centidegrees", 0, -9_000);
    let mut arm = document(vec![
        plate(),
        upper,
        part(3, BLUE, 34, 10, 10),
        part(4, HAND, 44, 4, 14),
    ]);
    follow(&mut arm, 3, 2);
    follow(&mut arm, 4, 3);
    arm
}

/// The pixel this far along the arm, in shares of the width from the shoulder.
fn along(document: &Document, share: f64, degrees: f64) -> (u32, u32) {
    let [width, height] = [document.resolution.0, document.resolution.1].map(f64::from);
    let (sin, cos) = degrees.to_radians().sin_cos();
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let pixel = |at: f64| at.floor() as u32;
    (
        pixel(width * (0.2 + share * cos)),
        pixel(height / 2.0 + width * share * sin),
    )
}

#[test]
fn an_arm_of_three_layers_swings_from_the_shoulder() {
    let Some(mut r) = renderer() else {
        return;
    };
    let mut arm = arm();
    for (at, degrees) in [(0, 0.0), (2, -22.5), (4, -45.0), (6, -67.5), (8, -90.0)] {
        let image = near(&mut r, &arm, at, &format!("the arm at {at}"));
        for (share, rgb) in [(0.07, ORANGE), (0.19, BLUE), (0.26, HAND)] {
            let (x, y) = along(&arm, share, degrees);
            let label = format!("{share} along the arm at {at}");
            assert_r27(&px(&image, x, y), &linear(rgb), &label);
        }
        if at > 0 {
            let (x, y) = along(&arm, 0.26, 0.0);
            assert_r27(&px(&image, x, y), &linear(GREY), "where the hand was");
        }
    }
    // In a shot, and in one inside that, it swings the same.
    let shot = grouped(&arm, 1, &[2, 3, 4]);
    let nested = grouped(&shot, 2, &[1, shot_clip(&mut shot.clone(), 1).id.0]);
    for at in [0, 3, 8] {
        let flat = working(&mut r, &arm, at);
        for document in [&shot, &nested] {
            let worst = difference(&working(&mut r, document, at), &flat);
            assert!(worst <= 2.0 * ONE_STEP, "at {at}: {worst}");
        }
    }
    arm.fps = kinewright_core::Rational::new(10, 1).expect("a frame rate");
    // Compression rings beside hard edges in strong colours. A layer in another
    // place would be off by the difference of two colours, 90 or more.
    exports_as_it_previews(&mut r, &arm, 2, 40);

    if let Some(directory) = std::env::var_os("KINEWRIGHT_ARM_FRAMES") {
        arm.resolution = (1920, 1080);
        for at in 0..9 {
            let (scale, strategy) = (RenderScale::FullResolution, DecodeStrategy::Seek);
            let frame = r
                .render(&arm, TimeCode(at), arm.resolution, scale, strategy)
                .expect("the arm renders");
            let mut picture = format!("P6 {} {} 255\n", frame.width, frame.height).into_bytes();
            picture.extend(
                frame
                    .rgba
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|p| [p[0], p[1], p[2]]),
            );
            let file = std::path::Path::new(&directory).join(format!("arm-{at}.ppm"));
            std::fs::write(file, picture).expect("the picture is saved");
        }
    }
}

/// Chains of up to four layers with random transforms, under a title.
#[test]
fn chains_of_random_layers_match_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut pick = |low: i64, high: i64| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        low + i64::try_from(state % u64::try_from(high - low + 1).unwrap()).unwrap()
    };
    for round in 0..24 {
        let mut clips = vec![plate()];
        for (id, rgb) in [(2, ORANGE), (3, BLUE), (4, HAND)] {
            let mut place = transform(&[
                ("x_percent", pick(-20, 20)),
                ("y_basis_points", pick(-2_000, 2_000)),
                ("scale_x_percent", pick(40, 110)),
                ("scale_y_percent", pick(40, 110)),
                ("anchor_x_basis_points", pick(0, 10_000)),
                ("anchor_y_basis_points", pick(0, 10_000)),
            ]);
            let turn = [pick(-9_000, 9_000), pick(-9_000, 9_000)];
            place = moving(place, "rotation_centidegrees", turn[0], turn[1]);
            clips.push(solid(id, rgb, BlendMode::Normal, vec![place]));
        }
        clips.push(title_clip(5, TitlePosition::Center, vec![]));
        let mut document = document(clips);
        for clip in 3..=5 {
            follow(&mut document, clip, clip - 1);
        }
        near(&mut r, &document, pick(0, 8), &format!("round {round}"));
    }
}

/// Only the place is inherited: not the opacity, the switch or the transition
/// of a parent. A layer that follows a parent that does nothing keeps its exact
/// samples.
#[test]
fn a_hidden_parent_carries_its_layers_and_draws_nothing() {
    let Some(mut r) = renderer() else {
        return;
    };
    let place = &[("x_percent", 20), ("rotation_centidegrees", 3_000)][..];
    let child = || block(3, BLUE, &[("scale_percent", 30)]);
    let shown = |parent: Clip| {
        // Under the plate, so that a parent that is drawn does not show.
        document(vec![
            parent,
            solid(9, GREY, BlendMode::Normal, vec![]),
            following(child(), 2),
        ])
    };
    let expected = matched(&mut r, &shown(block(2, ORANGE, place)), 4, "a parent below");
    let mut off = block(2, ORANGE, place);
    off.enabled = false;
    let mut clear = block(2, ORANGE, place);
    clear.effects.push(opacity(2, 0));
    let entering = with_transition(block(2, ORANGE, place), "push_left", 9);
    for (label, parent) in [("off", off.clone()), ("clear", clear.clone())] {
        let above = document(vec![
            solid(9, GREY, BlendMode::Normal, vec![]),
            following(child(), 2),
            parent,
        ]);
        let image = matched(&mut r, &above, 4, label);
        assert_eq!(difference(&image, &expected), 0.0, "{label}");
    }
    // A layer that is entering pushes what is below it, and that is the parent
    // alone here.
    let pushed = working(&mut r, &shown(entering), 4);
    assert_eq!(difference(&pushed, &expected), 0.0, "entering");

    let title = || title_clip(3, TitlePosition::Center, vec![]);
    let still = document(vec![plate(), block(2, GREY, &[]), following(title(), 2)]);
    let free = document(vec![plate(), block(2, GREY, &[]), title()]);
    let exact = working(&mut r, &free, 4);
    assert_eq!(working(&mut r, &still, 4), exact);
    let layers = visual_layers_at(&still, TimeCode(4)).unwrap();
    assert!(
        layers.iter().all(|layer| match layer {
            TimelineVisualLayer::Title(title) => title.transition.carrier.is_none(),
            _ => true,
        }),
        "nothing to carry"
    );
}

/// A carried layer still enters across the screen, blends, takes a matte and
/// grades what is below it.
#[test]
fn carried_layers_enter_blend_and_grade_like_the_reference() {
    let Some(mut r) = renderer() else {
        return;
    };
    let parent = || {
        let turn = moving(transform(&[]), "rotation_centidegrees", 0, 6_000);
        let mut parent = solid(2, ORANGE, BlendMode::Normal, vec![turn]);
        parent.effects[0]
            .parameters
            .insert("scale_percent".to_owned(), ParamValue::Integer(70));
        parent
    };
    for transition in ["crossfade", "wipe_left", "push_left", "slide_up"] {
        let child = with_transition(block(3, BLUE, &[("scale_percent", 60)]), transition, 9);
        let frame = document(vec![plate(), parent(), following(child, 2)]);
        for at in [2, 6] {
            matched(&mut r, &frame, at, &format!("{transition} at {at}"));
        }
    }
    let mut child = block(3, BLUE, &[("scale_percent", 60)]);
    child.blend_mode = BlendMode::Multiply;
    let frame = document(vec![plate(), parent(), following(child, 2)]);
    matched(&mut r, &frame, 4, "multiply");

    let grade = effect(2, "primary_correction", &[("exposure_milli_stops", -1_000)]);
    let place = transform(&[("scale_percent", 40)]);
    let grade = adjustment(3, BlendMode::Normal, vec![place, grade]);
    let frame = document(vec![plate(), parent(), following(grade, 2)]);
    matched(&mut r, &frame, 4, "an adjustment");

    let mut shaped = block(3, BLUE, &[]);
    shaped.track_matte = Some(kinewright_core::TrackMatte {
        track: kinewright_core::TrackId(4),
        channel: kinewright_core::MatteChannel::Alpha,
        invert: false,
    });
    let matte = title_clip(4, TitlePosition::Center, vec![]);
    let frame = document(vec![plate(), parent(), shaped, following(matte, 2)]);
    matched(&mut r, &frame, 4, "a carried matte");
}
