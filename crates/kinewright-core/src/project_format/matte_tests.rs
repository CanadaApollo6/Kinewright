//! Mattes count while both clips are on screen, as they do in the renderer.

use super::size_tests::{WIDE, at_start, checks, fit, keyed, media, shaped, stack, with_shots};
use super::tests::{PORTRAIT, applied, effect, format, shot, track};
use super::*;
use crate::{
    AutomationCurve, Clip, ClipContent, ClipId, CompositeId, Keyframe, KeyframeInterpolation,
    MatteChannel, SolidColor, TimeCode, Title, TrackId, TrackMatte,
};

const SHAPES: [(u64, FormatCheck); 1] = [(1, FormatCheck::TrackMatte)];

fn hidden(mut clip: Clip) -> Clip {
    clip.enabled = false;
    clip
}

/// On from the start and off at `at`, or the other way round.
fn switched(mut clip: Clip, on_first: bool, at: i64) -> Clip {
    let key = |at, on| Keyframe {
        at: TimeCode(at),
        value: i64::from(on),
        interpolation: KeyframeInterpolation::Hold,
        tangent_in: 0,
        tangent_out: 0,
    };
    clip.enabled_curve = Some(Box::new(AutomationCurve {
        motion: None,
        keyframes: vec![key(0, on_first), key(at, !on_first)],
    }));
    clip
}

fn still(id: u64) -> Clip {
    media(id, 3, vec![fit((1200, 900), WIDE)])
}

fn title(id: u64) -> Clip {
    at_start(id, ClipContent::Title(Title::default()), 0, Vec::new())
}

fn takes_shape_from(mut clip: Clip, track: u64) -> Clip {
    clip.track_matte = Some(TrackMatte {
        track: TrackId(track),
        channel: MatteChannel::Luma,
        invert: false,
    });
    clip
}

/// The still is shown whole in the tall frame, as one that shapes nothing.
fn stands_alone(document: &Document) -> bool {
    let after = applied(document, &format(PORTRAIT, 30, true));
    let held = &after.clip(ClipId(2)).unwrap().effects[0];
    held.parameters == fit((1200, 900), PORTRAIT).parameters
}

#[test]
fn a_clip_that_is_switched_off_neither_takes_nor_gives_a_shape() {
    for (what, user, matte, together) in [
        ("both on", media(1, 1, vec![]), still(2), true),
        ("user off", hidden(media(1, 1, vec![])), still(2), false),
        ("matte off", media(1, 1, vec![]), hidden(still(2)), false),
        (
            "one after the other",
            switched(media(1, 1, vec![]), true, 20),
            switched(still(2), false, 20),
            false,
        ),
        (
            "for one frame",
            switched(media(1, 1, vec![]), true, 21),
            switched(still(2), false, 20),
            true,
        ),
        // The curve decides, not the switch below it.
        (
            "switched on by keys",
            switched(hidden(media(1, 1, vec![])), true, 20),
            still(2),
            true,
        ),
    ] {
        let document = shaped(user, matte);
        assert_eq!(checks(&document, PORTRAIT), [], "{what}");
        assert_eq!(!stands_alone(&document), together, "{what}");
    }
}

/// Text cannot follow footage, but only what shows can slip.
#[test]
fn a_matte_that_shows_nothing_is_not_listed() {
    let user = || media(1, 1, vec![]);
    let adjustment = at_start(2, ClipContent::Adjustment, 0, vec![]);
    for (what, clip, matte, expected) in [
        ("a title", user(), title(2), &SHAPES[..]),
        ("a hidden title", user(), hidden(title(2)), &[]),
        ("for hidden footage", hidden(user()), title(2), &[]),
        ("an adjustment", user(), adjustment, &[]),
    ] {
        assert_eq!(checks(&shaped(clip, matte), PORTRAIT), expected, "{what}");
    }
    // The title takes its own shape from a third track, which shows nothing.
    for (matte, expected) in [
        (
            media(3, 2, vec![]),
            &[(1, FormatCheck::TrackMatte), (2, FormatCheck::TrackMatte)][..],
        ),
        (hidden(media(3, 2, vec![])), &[]),
    ] {
        let clips = vec![
            takes_shape_from(user(), 2),
            takes_shape_from(title(2), 3),
            matte,
        ];
        assert_eq!(checks(&stack(clips), PORTRAIT), expected);
    }
}

/// Keys move the clip apart from its matte while one of them is off.
#[test]
fn only_the_frames_both_are_on_for_are_compared() {
    let slides = || {
        let still = effect("transform", &[("x_percent", 0)]);
        media(2, 2, vec![keyed(still, "x_percent", [0, 40])])
    };
    for (user, expected) in [
        (switched(media(1, 1, vec![]), true, 1), &[][..]),
        (switched(media(1, 1, vec![]), true, 2), &SHAPES[..]),
    ] {
        assert_eq!(checks(&shaped(user, slides()), PORTRAIT), expected);
    }
}

/// The matte ends before the clip's second key, so no key is where both are on
/// screen after their first frame.
#[test]
fn a_slide_to_a_key_after_the_matte_ends_is_listed() {
    let still = effect("transform", &[("x_percent", 0)]);
    let user = media(1, 1, vec![keyed(still, "x_percent", [0, 40])]);
    let mut matte = media(2, 2, vec![]);
    matte.source_range = TimeCode::ZERO..TimeCode(20);
    assert_eq!(checks(&shaped(user, matte), PORTRAIT), SHAPES);
}

/// Shot 2 keeps its size and shows shot 1, which does not. What shot 1 shapes,
/// or is shaped by, stays as it is, and only the matte is to check.
#[test]
fn a_resized_shot_and_a_partner_that_stays_are_listed_once() {
    let square = (1080, 1080);
    let nested = |id| at_start(id, ClipContent::Composite(CompositeId(1)), 0, vec![]);
    let grey = ClipContent::Solid(SolidColor { r: 9, g: 9, b: 9 });
    let off_centre = || vec![effect("transform", &[("scale_percent", 50)])];
    let partners: [&dyn Fn(u64) -> Clip; 3] = [
        &|id| media(id, 1, off_centre()),
        &|id| media(id, 3, vec![fit((1200, 900), square)]),
        &|id| at_start(id, grey.clone(), 0, off_centre()),
    ];
    for partner in partners {
        for shapes in [true, false] {
            let (user, matte) = if shapes {
                (nested(21), partner(22))
            } else {
                (partner(21), nested(22))
            };
            let mut inside = shot(2, square, vec![takes_shape_from(user, 13)]);
            inside.tracks.push(track(13, vec![matte]));
            let shown = at_start(1, ClipContent::Composite(CompositeId(2)), 0, vec![]);
            let shots = vec![shot(1, WIDE, vec![media(20, 1, vec![])]), inside];
            let document = with_shots(vec![shown], shots);
            let change = size_change(&document, PORTRAIT, true);
            let listed: Vec<_> = change.checks.into_iter().collect();
            let user = (CompositeId(2), ClipId(21), FormatCheck::TrackMatte);
            assert_eq!(listed, [user], "partner shapes: {shapes}");
            let kept = ClipId(if shapes { 22 } else { 21 });
            assert!(change.stretched.iter().all(|(_, clip)| *clip != kept));
            assert!(change.placed.iter().all(|layer| layer.clip != kept));
            let after = applied(&document, &format(PORTRAIT, 30, true));
            let held = |document: &Document| {
                let found = document.every_clip().find(|clip| clip.id == kept);
                found.cloned().expect("the partner is there")
            };
            assert_eq!(held(&after), held(&document));
            assert_eq!(checks(&document, (3840, 2160)), [], "the same shape");
        }
    }
}
