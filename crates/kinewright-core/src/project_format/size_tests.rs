//! What has to stay on the picture when the size changes: mattes, masks,
//! windows, tracked layers and nested shots.

use std::collections::{BTreeMap, BTreeSet};

use super::tests::{PORTRAIT, applied, asset, clip, effect, format, fps, shot, track};
use super::*;
use crate::{
    AutomationCurve, Clip, ClipContent, ClipId, CompositeId, CompositeShot, Effect, EffectId,
    Keyframe, KeyframeInterpolation, MatteChannel, MotionFollower, MotionSample, MotionTarget,
    MotionTrack, ShapeKind, SolidColor, TimeCode, Title, TrackId, TrackKind, TrackMatte,
    TrackMotion,
};

pub(super) const WIDE: (u32, u32) = (1920, 1080);

pub(super) fn at_start(id: u64, content: ClipContent, asset: u64, effects: Vec<Effect>) -> Clip {
    let mut clip = clip(id, content, asset);
    clip.timeline_start = TimeCode::ZERO;
    clip.effects = effects;
    for (id, effect) in (4..).zip(&mut clip.effects) {
        effect.id = EffectId(id);
    }
    clip
}

pub(super) fn media(id: u64, asset: u64, effects: Vec<Effect>) -> Clip {
    at_start(id, ClipContent::Media, asset, effects)
}

fn solid(id: u64, effects: Vec<Effect>) -> Clip {
    let grey = SolidColor { r: 9, g: 9, b: 9 };
    at_start(id, ClipContent::Solid(grey), 0, effects)
}

pub(super) fn fit(picture: (u32, u32), frame: (u32, u32)) -> Effect {
    let (x, y, fine) = crate::scale_to_frame_fit(picture, frame);
    effect(
        "transform",
        &[
            ("scale_x_percent", x),
            ("scale_y_percent", y),
            ("scale_fine_hundredths", fine),
        ],
    )
}

pub(super) fn keyed(mut effect: Effect, name: &str, values: [i64; 2]) -> Effect {
    let key = |at, value| Keyframe {
        at: TimeCode(at),
        value,
        interpolation: KeyframeInterpolation::Linear,
        tangent_in: 0,
        tangent_out: 0,
    };
    let curve = AutomationCurve {
        motion: None,
        keyframes: vec![key(0, values[0]), key(40, values[1])],
    };
    effect.keyframes.insert(name.to_owned(), curve);
    effect
}

/// One clip on each track, all on screen together. Assets: 1 and 2 are wide, 3
/// is a 4:3 still, 4 a square one and 5 is tall.
pub(super) fn stack(clips: Vec<Clip>) -> Document {
    with_shots(clips, Vec::new())
}

pub(super) fn with_shots(clips: Vec<Clip>, composites: Vec<CompositeShot>) -> Document {
    let mut document = Document {
        tracks: (1..)
            .zip(clips)
            .map(|(id, clip)| track(id, vec![clip]))
            .collect(),
        media_pool: vec![
            asset(1, Some(WIDE)),
            asset(2, Some((3840, 2160))),
            asset(3, Some((1200, 900))),
            asset(4, Some((600, 600))),
            asset(5, Some(PORTRAIT)),
        ],
        composites,
        fps: fps(30),
        ..Document::default()
    };
    for shot in &mut document.composites {
        shot.duration = TimeCode(50);
    }
    document.recompute_duration().unwrap();
    document.validate().unwrap();
    document
}

/// Clip 1 takes its shape from the track above it.
pub(super) fn shaped(mut clip: Clip, matte: Clip) -> Document {
    clip.track_matte = Some(TrackMatte {
        track: TrackId(2),
        channel: MatteChannel::Luma,
        invert: false,
    });
    stack(vec![clip, matte])
}

pub(super) fn checks(document: &Document, to: (u32, u32)) -> Vec<(u64, FormatCheck)> {
    checks_when(document, to, true)
}

fn checks_when(document: &Document, to: (u32, u32), keep: bool) -> Vec<(u64, FormatCheck)> {
    let found = size_change(document, to, keep).checks;
    found
        .into_iter()
        .map(|(_, clip, what)| (clip.0, what))
        .collect()
}

fn scale(document: &Document, id: u64) -> [f64; 2] {
    let transform = &document.clip(ClipId(id)).unwrap().effects[0];
    let value =
        |name| f64::from(i32::try_from(transform.static_integer_parameter(name).unwrap()).unwrap());
    ["scale_x_percent", "scale_y_percent"]
        .map(|side| value(side) * value("scale_fine_hundredths") / 1_000_000.0)
}

/// Footage is enlarged by a crop, so a still that shapes it is too, instead of
/// being shown whole.
#[test]
fn a_still_and_the_footage_it_shapes_stay_together() {
    for swapped in [false, true] {
        let (still, footage) = (vec![fit((1200, 900), WIDE)], Vec::new());
        let document = if swapped {
            shaped(media(1, 3, still), media(2, 1, footage))
        } else {
            shaped(media(1, 1, footage), media(2, 3, still))
        };
        let still = if swapped { 1 } else { 2 };
        let after = applied(&document, &format(PORTRAIT, 30, true));
        // 1080 of the 1920 pixels height, times 1920 / 1080: all of it. Its width
        // was 1440 and is 2560.
        let [x, y] = scale(&after, still);
        assert!((x * 1080.0 - 2560.0).abs() < 2.0, "{x}");
        assert!((y * 1920.0 - 1920.0).abs() < 2.0, "{y}");
        assert_eq!(checks(&document, PORTRAIT), []);
        // And back, to where it was.
        let back = applied(&after, &format(WIDE, 30, true));
        let [x, y] = scale(&back, still);
        assert!((x * 1920.0 - 1440.0).abs() < 2.0, "{x}");
        assert!((y * 1080.0 - 1080.0).abs() < 2.0, "{y}");
        assert_eq!(checks(&after, WIDE), []);
    }
}

#[test]
fn stills_of_two_shapes_that_shape_each_other_are_both_shown_whole() {
    let document = shaped(
        media(1, 3, vec![fit((1200, 900), WIDE)]),
        media(2, 4, vec![fit((600, 600), WIDE)]),
    );
    let after = applied(&document, &format(PORTRAIT, 30, true));
    let [x, _] = scale(&after, 1);
    assert!((x * 1080.0 - 1080.0).abs() < 2.0, "{x}");
    // 1080 pixels in the old frame, and three quarters of it now.
    let [x, y] = scale(&after, 2);
    assert!((x * 1080.0 - 810.0).abs() < 2.0, "{x}");
    assert!((y * 1920.0 - 810.0).abs() < 2.0, "{y}");
    assert_eq!(checks(&document, PORTRAIT), []);
}

#[test]
fn a_matte_that_cannot_follow_is_listed() {
    let moved = |name, value| effect("transform", &[(name, value)]);
    let shapes = [(1, FormatCheck::TrackMatte)];
    for (what, user, matte, expected) in [
        ("the same picture", vec![], media(2, 2, vec![]), &[][..]),
        (
            "moved together",
            vec![moved("x_percent", 20)],
            media(2, 2, vec![moved("x_percent", 20)]),
            &[],
        ),
        (
            "moved apart",
            vec![],
            media(2, 2, vec![moved("x_percent", 20)]),
            &shapes,
        ),
        (
            "keys that part them",
            vec![],
            media(
                2,
                2,
                vec![keyed(moved("x_percent", 0), "x_percent", [0, 9])],
            ),
            &shapes,
        ),
        (
            // The height of the frame grows by as much as the footage.
            "keys along the side that grows with the crop",
            vec![],
            media(
                2,
                2,
                vec![keyed(moved("y_percent", 0), "y_percent", [0, 9])],
            ),
            &[],
        ),
        (
            "cropped off centre",
            vec![effect("reframe", &[("focus_x_percent", 30)])],
            media(2, 2, vec![]),
            &shapes,
        ),
        ("a colour", vec![], solid(2, vec![]), &shapes),
    ] {
        let document = shaped(media(1, 1, user), matte);
        assert_eq!(checks(&document, PORTRAIT), expected, "{what}");
        assert_eq!(checks(&document, (3840, 2160)), [], "{what}, larger");
        assert_eq!(
            checks_when(&document, PORTRAIT, false),
            [],
            "{what}, stretched as one"
        );
    }
    let title = at_start(2, ClipContent::Title(Title::default()), 0, Vec::new());
    let look = vec![effect("shape", &[("width_basis_points", 4_000)])];
    let ellipse = at_start(2, ClipContent::Shape(ShapeKind::Ellipse), 0, look);
    for matte in [title, ellipse] {
        let document = shaped(media(1, 1, vec![]), matte);
        for keep in [false, true] {
            assert_eq!(checks_when(&document, PORTRAIT, keep), shapes);
        }
    }
    // They are not on screen together, so nothing is shaped.
    let mut later = media(2, 3, vec![fit((1200, 900), WIDE)]);
    later.timeline_start = TimeCode(200);
    let document = shaped(media(1, 1, vec![]), later);
    assert_eq!(checks(&document, PORTRAIT), []);
    let after = applied(&document, &format(PORTRAIT, 30, true));
    let mut whole = fit((1200, 900), PORTRAIT);
    whole.id = after.clip(ClipId(2)).unwrap().effects[0].id;
    assert_eq!(after.clip(ClipId(2)).unwrap().effects, [whole]);
}

#[test]
fn areas_on_a_cropped_picture_are_listed() {
    let window = |rotation| {
        effect(
            "primary_correction",
            &[
                ("matte_enabled", 1),
                ("matte_window_count", 1),
                ("matte_window0_rotation_centidegrees", rotation),
            ],
        )
    };
    let mask = || effect("mask", &[("center_x_percent", 70)]);
    let mask_window = |rotation| {
        effect(
            "mask",
            &[
                ("window_count", 2),
                ("window1_rotation_centidegrees", rotation),
            ],
        )
    };
    let edges = || effect("crop", &[("left_percent", 10)]);
    let key = || effect("chroma_key", &[("key_green", 255)]);
    for (what, clip, kept, stretched) in [
        (
            "mask",
            media(1, 1, vec![mask()]),
            vec![FormatCheck::Mask],
            vec![],
        ),
        (
            "window",
            media(1, 1, vec![window(0)]),
            vec![FormatCheck::PowerWindow],
            vec![],
        ),
        (
            "turned window",
            media(1, 1, vec![window(3_000)]),
            vec![FormatCheck::PowerWindow],
            vec![FormatCheck::PowerWindow],
        ),
        (
            "mask window",
            media(1, 1, vec![mask_window(0)]),
            vec![FormatCheck::Mask],
            vec![],
        ),
        (
            "turned mask window",
            media(1, 1, vec![mask_window(3_000)]),
            vec![FormatCheck::Mask],
            vec![FormatCheck::Mask],
        ),
        (
            "edges",
            media(1, 1, vec![edges()]),
            vec![FormatCheck::Crop],
            vec![],
        ),
        ("key", media(1, 1, vec![key()]), vec![], vec![]),
        // Shown whole again, so the mask is where it was on the still.
        (
            "still",
            media(1, 3, vec![fit((1200, 900), WIDE), mask()]),
            vec![],
            vec![],
        ),
        // Tall footage fills the tall frame as it is.
        ("tall", media(1, 5, vec![mask()]), vec![], vec![]),
        (
            "colour",
            solid(1, vec![mask()]),
            vec![FormatCheck::Mask],
            vec![FormatCheck::Mask],
        ),
        (
            "grade below",
            at_start(1, ClipContent::Adjustment, 0, vec![window(0)]),
            vec![FormatCheck::PowerWindow],
            vec![FormatCheck::PowerWindow],
        ),
    ] {
        let document = stack(vec![clip]);
        let expect =
            |checks: Vec<FormatCheck>| checks.into_iter().map(|what| (1, what)).collect::<Vec<_>>();
        assert_eq!(
            checks_when(&document, PORTRAIT, true),
            expect(kept),
            "{what}"
        );
        assert_eq!(
            checks_when(&document, PORTRAIT, false),
            expect(stretched),
            "{what}"
        );
        assert_eq!(checks(&document, (3840, 2160)), [], "{what}, larger");
    }
}

/// A crop that follows a subject keeps following it in the new shape. One that
/// changes shape itself, or has a shape of its own, is left alone and listed.
#[test]
fn keyed_crops_follow_or_are_listed() {
    let crop = |shape| effect("reframe", &[("target_aspect_basis_points", shape)]);
    let follows = keyed(crop(17_778), "focus_x_percent", [30, 60]);
    let document = stack(vec![media(1, 1, vec![follows.clone()])]);
    let after = applied(&document, &format(PORTRAIT, 30, true));
    let mut expected = crop(5_625);
    expected.keyframes = follows.keyframes;
    assert_eq!(after.clip(ClipId(1)).unwrap().effects, [expected]);
    assert_eq!(checks(&document, PORTRAIT), []);

    for crop in [
        keyed(crop(17_778), "target_aspect_basis_points", [17_778, 10_000]),
        crop(10_000),
    ] {
        let document = stack(vec![media(1, 1, vec![crop])]);
        assert_eq!(checks(&document, PORTRAIT), [(1, FormatCheck::Crop)]);
        let after = applied(&document, &format(PORTRAIT, 30, true));
        assert_eq!(after.tracks, document.tracks);
    }
}

#[test]
fn only_animated_shape_dimensions_qualify_the_size_as_a_first_frame() {
    use crate::{SHAPE_FILL, SHAPE_HEIGHT, SHAPE_OUTLINE_WIDTH, SHAPE_WIDTH};
    let changes = |kind, field, values| {
        let look = keyed(effect("shape", &[]), field, values);
        let clip = at_start(1, ClipContent::Shape(kind), 0, vec![look]);
        let change = size_change(&stack(vec![clip]), (3840, 2160), true);
        assert_eq!(change.placed.len(), 1);
        change.placed[0].moves
    };
    let rectangle = ShapeKind::Rectangle;
    let arrow = ShapeKind::ARROW;
    assert!(changes(rectangle, SHAPE_WIDTH, [4000, 5000]));
    assert!(changes(rectangle, SHAPE_HEIGHT, [3000, 4000]));
    assert!(changes(arrow, SHAPE_WIDTH, [4000, 5000]));
    assert!(changes(arrow, SHAPE_OUTLINE_WIDTH, [100, 200]));
    assert!(!changes(rectangle, SHAPE_WIDTH, [4000, 4000]));
    assert!(!changes(rectangle, SHAPE_FILL[0], [0, 255]));
    assert!(!changes(rectangle, SHAPE_OUTLINE_WIDTH, [100, 200]));
    assert!(!changes(arrow, SHAPE_HEIGHT, [3000, 4000]));
}

#[test]
fn the_size_report_includes_a_shapes_reframe_and_its_moving_focus() {
    // A square taken from the 1920x1080 frame stretches 432 pixels to
    // 768. The first focus puts its centre 192 source pixels to the right.
    let reframe = effect(
        "reframe",
        &[
            ("target_aspect_basis_points", 10_000),
            ("focus_x_percent", 75),
        ],
    );
    let focus = keyed(reframe, "focus_x_basis_points", [4000, 6100]);
    let clip = at_start(
        1,
        ClipContent::Shape(ShapeKind::Rectangle),
        0,
        vec![effect("shape", &[]), focus],
    );
    let document = stack(vec![clip]);
    document.validate().unwrap();
    let change = size_change(&document, (3840, 2160), false);
    let [placed] = change.placed.as_slice() else {
        panic!("missing shape")
    };
    assert_eq!(placed.size, [[768, 432], [1536, 864]]);
    assert_eq!(placed.position, [[341, 0], [683, 0]]);
    assert!(placed.moves);
    assert_eq!(
        layer_places(&document, &BTreeSet::from([ClipId(1)]))[&ClipId(1)],
        (placed.position[0], placed.size[0])
    );
}

/// A square inset stays square: its crop changes by as much as the frame does.
#[test]
fn an_inset_keeps_its_shape() {
    let sizes = effect(
        "transform",
        &[("scale_x_percent", 27), ("scale_y_percent", 48)],
    );
    let crop = effect("reframe", &[("target_aspect_basis_points", 10_000)]);
    let document = stack(vec![media(1, 1, vec![sizes, crop])]);
    let change = size_change(&document, PORTRAIT, true);
    assert_eq!(change.placed[0].size, [[518, 518], [292, 922]]);
    let after = applied(&document, &format(PORTRAIT, 30, true));
    let crop = &after.clip(ClipId(1)).unwrap().effects[1];
    assert_eq!(
        crop.static_integer_parameter("target_aspect_basis_points"),
        Some(3_164),
        "the shape of 292 x 922"
    );
}

/// Every motion track is tied to the size it was made at, so its layers are
/// listed even when the shape stays.
#[test]
fn tracked_layers_are_listed() {
    let sample = |frame| MotionSample {
        frame: TimeCode(frame),
        center: [5_000; 2],
        scale_basis_points: 10_000,
        rotation_centidegrees: 0,
        confidence: 9_000,
        held: false,
        pose_carried: false,
        recovered: false,
    };
    let mut document = stack(vec![
        media(1, 1, vec![]),
        solid(2, vec![effect("transform", &[("x_percent", 5)])]),
    ]);
    let path = |followers| MotionTrack {
        timeline: MAIN_TIMELINE,
        source_clip: Some(ClipId(1)),
        source_signature: "0".repeat(64),
        center: [5_000; 2],
        box_size: [1_000; 2],
        step_frames: 1,
        corrections: Vec::new(),
        motion: TrackMotion::Position,
        samples: vec![sample(0), sample(1)],
        followers,
    };
    let follower = MotionFollower {
        clip: ClipId(2),
        effect: EffectId(4),
        target: MotionTarget::Graphic {
            motion: TrackMotion::Position,
        },
        signature: "0".repeat(64),
    };
    for (followers, clip) in [(vec![follower], 2), (Vec::new(), 1)] {
        document.motion_tracks = BTreeMap::from([("face".to_owned(), path(followers))]);
        document.validate().unwrap();
        for size in [PORTRAIT, (3840, 2160)] {
            assert_eq!(checks(&document, size), [(clip, FormatCheck::MotionTrack)]);
        }
    }
}

/// A shot of the old size inside another one of the old size follows with it.
/// Inside a shot that keeps its size, it is cropped to where it was.
#[test]
fn nested_shots_follow_at_every_depth() {
    let nested = |id, shown| at_start(id, ClipContent::Composite(CompositeId(shown)), 0, vec![]);
    let shots = vec![
        shot(1, WIDE, vec![media(20, 1, vec![])]),
        shot(2, WIDE, vec![nested(21, 1)]),
        shot(3, (640, 360), vec![nested(22, 1)]),
        // A saved graphic that nothing shows.
        shot(
            4,
            WIDE,
            vec![at_start(
                23,
                ClipContent::Title(Title::default()),
                0,
                vec![],
            )],
        ),
    ];
    let document = with_shots(vec![nested(1, 2), nested(2, 3)], shots);

    let change = size_change(&document, PORTRAIT, true);
    assert_eq!(change.shots, [1, 2, 4].map(CompositeId));
    assert_eq!(change.other_shots, [CompositeId(3)]);
    let cropped = [
        (MAIN_TIMELINE, ClipId(2)),
        (CompositeId(1), ClipId(20)),
        (CompositeId(3), ClipId(22)),
    ];
    assert_eq!(change.stretched, cropped);
    assert_eq!(change.titles.len(), 1);

    let after = applied(&document, &format(PORTRAIT, 30, true));
    let sizes: Vec<_> = after
        .composites
        .iter()
        .map(|shot| shot.resolution)
        .collect();
    assert_eq!(sizes, [PORTRAIT, PORTRAIT, (640, 360), PORTRAIT]);
    let crops: BTreeMap<_, _> = (after.every_clip())
        .filter_map(|clip| {
            let crop = clip
                .effects
                .iter()
                .find(|effect| effect.name == "reframe")?;
            crop.static_integer_parameter("target_aspect_basis_points")
                .map(|shape| (clip.id.0, shape))
        })
        .collect();
    assert_eq!(
        crops,
        BTreeMap::from([(2, 5_625), (20, 5_625), (22, 17_778)])
    );
}

/// The change is the same whichever timeline the document is open at.
#[test]
fn a_change_is_the_projects_from_inside_a_shot() {
    let clips = vec![
        media(1, 1, vec![]),
        at_start(2, ClipContent::Composite(CompositeId(1)), 0, vec![]),
    ];
    let shots = vec![shot(1, (640, 360), vec![media(20, 1, vec![])])];
    let mut document = with_shots(clips, shots);
    let expected = size_change(&document, PORTRAIT, true);
    assert_ne!(expected.stretched, []);
    document.enter(CompositeId(1)).unwrap();
    assert_eq!(size_change(&document, PORTRAIT, true), expected);
    assert_eq!(expected.checks, BTreeSet::new());
}

/// The count can come from keys alone, and keys replace a stored one.
#[test]
fn a_window_that_keys_switch_on_is_listed() {
    let window = |stored: &[(&str, i64)], counts: [i64; 2]| {
        let mut parameters = vec![("matte_enabled", 1)];
        parameters.extend(stored);
        let mut held = effect("primary_correction", &parameters);
        held = keyed(held, "matte_window_count", counts);
        for curve in held.keyframes.values_mut() {
            for key in &mut curve.keyframes {
                key.interpolation = KeyframeInterpolation::Hold;
            }
        }
        held
    };
    let turned = ("matte_window0_rotation_centidegrees", 3_000);
    let listed = [(1, FormatCheck::PowerWindow)];
    for (stored, counts, kept, stretched) in [
        (vec![], [0, 1], &listed[..], &[][..]),
        (vec![turned], [0, 1], &listed, &listed),
        (
            vec![turned, ("matte_window_count", 0)],
            [0, 2],
            &listed,
            &listed,
        ),
        (vec![turned, ("matte_window_count", 1)], [0, 0], &[], &[]),
    ] {
        let document = stack(vec![media(1, 1, vec![window(&stored, counts)])]);
        assert_eq!(checks_when(&document, PORTRAIT, true), kept, "{counts:?}");
        assert_eq!(
            checks_when(&document, PORTRAIT, false),
            stretched,
            "{counts:?}"
        );
    }
}

/// A frame too small for the text cannot be drawn at all, whatever its shape.
/// The size is still allowed.
#[test]
fn a_title_with_no_room_is_listed() {
    let title = |id| {
        let title = Title {
            text: "Four words of text".into(),
            ..Title::default()
        };
        at_start(id, ClipContent::Title(title), 0, Vec::new())
    };
    let nested = at_start(2, ClipContent::Composite(CompositeId(1)), 0, vec![]);
    // The title in the shot stays in the frame it was in.
    let shots = vec![shot(1, (640, 360), vec![title(20)])];
    let document = with_shots(vec![title(1), nested], shots);
    let fits = [(1, FormatCheck::TitleFit)];
    for (size, expected) in [
        ((16, 16), &fits[..]),
        ((16, 120), &fits),
        ((64, 36), &fits),
        (PORTRAIT, &[]),
        ((3840, 2160), &[]),
    ] {
        for keep in [true, false] {
            assert_eq!(checks_when(&document, size, keep), expected, "{size:?}");
        }
        applied(&document, &format(size, 30, true));
    }
}

/// Fitted with its partner, the still would be thinner than can be stored. It
/// stays as it is, instead of taking the shape of the frame.
#[test]
fn a_still_too_thin_to_fit_again_is_left_alone() {
    let sliver = || {
        effect(
            "transform",
            &[
                ("scale_x_percent", 100),
                ("scale_y_percent", 1),
                ("scale_fine_hundredths", 100),
            ],
        )
    };
    let mut document = shaped(media(1, 3, vec![sliver()]), media(2, 3, vec![sliver()]));
    document.resolution = (8192, 16);
    let after = applied(&document, &format((16, 8192), 30, true));
    assert_eq!(after.tracks, document.tracks);
}

/// Effect numbers can be anything, so the last one may have none after it.
#[test]
fn a_crop_gets_a_number_that_is_free() {
    let ids = |held: &[u64]| {
        let blur = |id: &u64| Effect {
            id: EffectId(*id),
            ..effect("opacity", &[("percent", 50)])
        };
        let mut clip = media(1, 1, vec![]);
        clip.effects = held.iter().map(blur).collect();
        let after = applied(&stack(vec![clip]), &format(PORTRAIT, 30, true));
        let effects = &after.clip(ClipId(1)).unwrap().effects;
        effects.last().unwrap().id.0
    };
    assert_eq!(ids(&[]), 1);
    assert_eq!(ids(&[1, 7]), 8);
    assert_eq!(ids(&[u64::MAX]), 1);
    assert_eq!(ids(&[1, 2, 4, u64::MAX]), 3);
}

#[test]
fn the_places_of_layers_are_found_on_every_timeline() {
    let aside = |id| solid(id, vec![effect("transform", &[("x_percent", 25)])]);
    let nested = at_start(2, ClipContent::Composite(CompositeId(1)), 0, vec![]);
    let shots = vec![shot(1, (640, 360), vec![aside(20)])];
    let mut document = with_shots(vec![aside(1), nested, aside(3), solid(4, vec![])], shots);
    document.tracks[2].kind = TrackKind::Audio;
    let asked = BTreeSet::from([1, 3, 4, 20, 99].map(ClipId));
    let expected = BTreeMap::from([
        (ClipId(1), ([480, 0], [1920, 1080])),
        (ClipId(4), ([0, 0], [1920, 1080])),
        (ClipId(20), ([160, 0], [640, 360])),
    ]);
    assert_eq!(layer_places(&document, &asked), expected);
    let opened = document.opened_at(CompositeId(1)).unwrap();
    assert_eq!(layer_places(&opened, &asked), expected);
    assert_eq!(layer_places(&document, &BTreeSet::new()), BTreeMap::new());
}

/// A layer that follows another is listed where it is drawn, and looked at
/// again when the frame takes another shape.
#[test]
fn carried_layers_are_listed_where_their_parents_put_them() {
    let link = |parent| {
        Some(Box::new(crate::ParentLink {
            clip: Some(ClipId(parent)),
            ..crate::ParentLink::default()
        }))
    };
    let arm = effect(
        "transform",
        &[("rotation_centidegrees", 9_000), ("y_percent", 10)],
    );
    let mut hand = solid(2, vec![effect("transform", &[("x_percent", 25)])]);
    hand.parent = link(1);
    let mut plain = solid(3, vec![]);
    plain.parent = link(2);
    let document = stack(vec![solid(1, vec![arm]), hand, plain]);
    // A quarter turn takes 480 to the right to 480 down.
    let quarter = ([0, 480 + 108], [1920, 1080]);
    let asked = BTreeSet::from([ClipId(2), ClipId(3)]);
    assert_eq!(
        layer_places(&document, &asked),
        BTreeMap::from([(ClipId(2), quarter), (ClipId(3), quarter)])
    );
    let change = size_change(&document, PORTRAIT, true);
    let listed: Vec<_> = (change.placed.iter())
        .map(|placed| (placed.clip.0, placed.position))
        .collect();
    let wide_and_tall = [[0, 588], [0, 270 + 192]];
    assert_eq!(
        listed,
        [
            (1, [[0, 108], [0, 192]]),
            (2, wide_and_tall),
            (3, wide_and_tall)
        ]
    );
    let shifted = [(2, FormatCheck::Parent), (3, FormatCheck::Parent)];
    assert_eq!(checks(&document, PORTRAIT), shifted);
    assert_eq!(checks(&document, (3840, 2160)), []);
}

/// Carried by the same parent, a matte stays on its layer. Carried by another,
/// it has to be looked at.
#[test]
fn a_matte_that_follows_another_parent_is_looked_at() {
    for (parent, expected) in [(Some(3), false), (None, true)] {
        let mut document = shaped(media(1, 1, vec![]), media(2, 1, vec![]));
        document.tracks.push(track(3, vec![solid(3, vec![])]));
        let link = |clip: u64| {
            Some(Box::new(crate::ParentLink {
                clip: Some(ClipId(clip)),
                ..crate::ParentLink::default()
            }))
        };
        for (track, parent) in [(0, Some(3)), (1, parent)] {
            document.tracks[track].clips[0].parent = parent.and_then(link);
        }
        document.validate().unwrap();
        let found = checks(&document, PORTRAIT);
        assert_eq!(found.contains(&(1, FormatCheck::TrackMatte)), expected);
    }
}

#[test]
fn the_size_report_keeps_a_shape_that_grows_from_zero_width() {
    // The short side stays 1080. A square crop stretches a 432 px shape to
    // 768 or 1024 pixels, although the widths match at the start of the clip.
    let geometry = |values| {
        let look = keyed(effect("shape", &[]), crate::SHAPE_WIDTH, values);
        let square = effect("reframe", &[("target_aspect_basis_points", 10_000)]);
        let clip = at_start(
            1,
            ClipContent::Shape(ShapeKind::Rectangle),
            0,
            vec![look, square],
        );
        let document = stack(vec![clip]);
        document.validate().unwrap();
        size_change(&document, (2560, 1080), false).placed
    };

    assert!(geometry([0, 0]).is_empty());
    assert_eq!(geometry([4000, 4000])[0].size, [[768, 432], [1024, 432]]);
    let report = geometry([0, 4000]);
    let [placed] = report.as_slice() else {
        panic!("missing growing shape");
    };
    assert_eq!(placed.size, [[0, 432]; 2]);
    assert!(placed.moves);
}

#[test]
fn a_shape_animated_in_the_same_pixels_is_absent_from_the_resize_report() {
    for values in [[0, 4000], [2000, 4000], [4000, 5000]] {
        let look = keyed(effect("shape", &[]), crate::SHAPE_WIDTH, values);
        let clip = at_start(1, ClipContent::Shape(ShapeKind::Rectangle), 0, vec![look]);
        let document = stack(vec![clip]);
        document.validate().unwrap();
        for to in [(2560, 1080), (1080, 1080)] {
            let report = size_change(&document, to, false);
            assert!(
                report.placed.is_empty(),
                "{values:?} to {to:?}: {:?}",
                report.placed
            );
        }
    }
}

fn assert_shape_moves_between_samples(
    transform: Effect,
    last: i64,
    width: u32,
    witness: i64,
    x: [i64; 2],
) {
    let report = |transform| {
        let mut clip = at_start(
            1,
            ClipContent::Shape(ShapeKind::Rectangle),
            0,
            vec![effect("shape", &[]), transform],
        );
        clip.source_range.end = TimeCode(last + 1);
        let document = stack(vec![clip]);
        size_change(&document, (width, 1080), false).placed
    };
    for frame in [0, last / 2, last] {
        assert!(report(transform.evaluated_at(TimeCode(frame))).is_empty());
    }
    let frozen = report(transform.evaluated_at(TimeCode(witness)));
    assert_eq!(frozen.len(), 1);
    assert_eq!(frozen[0].position, x.map(|offset| [offset, 0]));

    let placed = report(transform);
    assert_eq!(placed.len(), 1);
    assert_eq!(placed[0].position, [[0, 0]; 2]);
    assert_eq!(placed[0].size, [[432, 432]; 2]);
    assert!(placed[0].moves);
}

#[test]
fn a_shape_turning_twice_about_an_offset_anchor_moves_in_a_wider_frame() {
    let pivot = effect("transform", &[("anchor_x_basis_points", 4_000)]);
    let turn = keyed(pivot, "rotation_centidegrees", [-36_000, 36_000]);
    assert_shape_moves_between_samples(turn, 40, 2560, 10, [-384, -512]);
}

#[test]
fn a_shape_can_move_one_pixel_only_between_samples() {
    let mut slide = keyed(effect("transform", &[]), "x_basis_points", [0, 8]);
    slide.keyframes.get_mut("x_basis_points").unwrap().keyframes[1].at = TimeCode(8);
    assert_shape_moves_between_samples(slide, 8, 2400, 7, [1, 2]);
}

#[test]
fn a_wider_frame_only_moves_the_shape_if_its_parent_moves_horizontally() {
    let child_placement = |axis: &str, last| {
        let centred = keyed(effect("transform", &[]), "x_basis_points", [0, 0]);
        let mut slide = keyed(centred, axis, [0, 10]);
        slide.keyframes.get_mut(axis).unwrap().keyframes[1].at = TimeCode(last);
        let parent = solid(1, vec![slide]);
        let mut child = at_start(
            2,
            ClipContent::Shape(ShapeKind::Rectangle),
            0,
            vec![effect("shape", &[])],
        );
        child.source_range.end = TimeCode(last + 1);
        child.parent = Some(Box::new(crate::ParentLink {
            clip: Some(ClipId(1)),
            ..crate::ParentLink::default()
        }));
        let document = stack(vec![parent, child]);
        size_change(&document, (2560, 1080), false)
            .placed
            .into_iter()
            .find(|placed| placed.clip == ClipId(2))
    };
    for last in [40, 1_000_000] {
        let horizontal = child_placement("x_percent", last).unwrap();
        assert_eq!(horizontal.position, [[0, 0]; 2]);
        assert!(horizontal.moves);
        assert_eq!(child_placement("y_percent", last), None);
    }
}

#[test]
fn a_shape_only_follows_the_part_of_its_grandparents_slide_that_it_shows() {
    let link = |id| {
        Some(Box::new(crate::ParentLink {
            clip: Some(ClipId(id)),
            ..crate::ParentLink::default()
        }))
    };
    let listed = |duration| {
        let mut slide = keyed(effect("transform", &[]), "x_basis_points", [0, 8]);
        slide.keyframes.get_mut("x_basis_points").unwrap().keyframes[1].at = TimeCode(8);
        let mut grandparent = solid(1, vec![slide]);
        grandparent.timeline_start = TimeCode(100);
        let mut parent = solid(2, vec![]);
        parent.parent = link(1);
        let mut child = at_start(
            3,
            ClipContent::Shape(ShapeKind::Rectangle),
            0,
            vec![effect("shape", &[])],
        );
        child.parent = link(2);
        child.timeline_start = TimeCode(96);
        child.source_range.end = TimeCode(duration);
        let document = stack(vec![grandparent, parent, child]);
        size_change(&document, (2400, 1080), false)
            .placed
            .into_iter()
            .any(|placed| placed.clip == ClipId(3))
    };
    // Only timeline frame 107 moves by a pixel.
    assert!(!listed(11));
    assert!(listed(12));
}
