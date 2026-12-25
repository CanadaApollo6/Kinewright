use std::cell::Cell;

use super::super::{Template, TimeCode, TrackingInput, TrackingProgress, follow, similarity};
use super::*;

const HALF: [f64; 2] = [19.0, 13.0];

fn pose(center: [f64; 2]) -> Pose {
    Pose {
        center,
        scale: 1.0,
        degrees: 0.0,
    }
}

/// Squares between teal and red, with the same teal and red card at every centre.
fn picture(ground: impl Fn(usize) -> u8, cards: &[[usize; 2]]) -> RgbaImage {
    let mut pixels = vec![255; 384 * 216 * 4];
    for (at, pixel) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (x, y) = (at % 384, at / 384);
        let shade = ground(x / 7 * 31 + y / 7 * 57);
        pixel[..3].copy_from_slice(&[shade, 255 - shade, 255 - shade]);
        for &[left, top] in cards {
            if x.abs_diff(left) <= 19 && y.abs_diff(top) <= 13 {
                pixel[..3].copy_from_slice(if x < left || y + 5 < top {
                    &[250, 30, 30]
                } else {
                    &[20, 230, 230]
                });
            }
        }
    }
    RgbaImage {
        width: 384,
        height: 216,
        pixels,
    }
}

fn mottled(square: usize) -> u8 {
    u8::try_from(square * square % 71 * 2 + 110).unwrap()
}

#[test]
fn cancelling_stops_a_search_that_is_already_running() {
    for motion in [TrackMotion::Position, TrackMotion::PositionScaleRotation] {
        let args = TrackingInput {
            source_clip: kinewright_core::ClipId(1),
            center: [2617, 2801],
            box_size: [1000, 1200],
            step_frames: 1,
            corrections: &[],
            motion,
        };
        let frames = [0, 1, 2, 3].map(TimeCode);
        let first = picture(mottled, &[[100, 60]]);
        let progress = TrackingProgress::default();
        let image_at = |frame| {
            if frame == frames[3] {
                progress.cancel();
            }
            Ok(picture(mottled, &[]))
        };
        let result = if motion == TrackMotion::Position {
            let template =
                Template::new(first, frames[0], args.center, args.box_size, None).unwrap();
            follow(template, &args, &frames, &progress, image_at)
        } else {
            similarity::track(first, &args, &frames, &progress, image_at)
        };
        assert_eq!(result.unwrap_err(), "Tracking cancelled.", "{motion:?}");
    }
}

#[test]
fn a_lookalike_in_the_first_picture_settles_the_second_without_a_search() {
    let image = picture(mottled, &[[100, 60], [300, 150]]);
    let subject = pose([100.0, 60.0]);
    let progress = TrackingProgress::default();
    let mut recovery =
        Recovery::new(&image, subject, 1.0, HALF, TrackMotion::Position, &progress).unwrap();
    let looks = Cell::new(0);
    let refine = |_: &RgbaImage, pose, _| {
        looks.set(looks.get() + 1);
        Place { pose, error: 0.1 }
    };
    recovery.compare(&image, subject, refine).unwrap();
    let first = looks.replace(0);
    assert!(first > 0);
    recovery.compare(&image, subject, refine).unwrap();
    assert_eq!(looks.get(), 0);
}

/// Whether a subject is accepted when every place refines to the same spot.
fn accepted_when_all_places_merge(ground: impl Fn(usize) -> u8) -> bool {
    let image = picture(ground, &[[100, 60]]);
    let subject = pose([100.0, 60.0]);
    let progress = TrackingProgress::default();
    let mut recovery =
        Recovery::new(&image, subject, 1.0, HALF, TrackMotion::Position, &progress).unwrap();
    let refine = |_: &RgbaImage, _, _| Place {
        pose: subject,
        error: 0.1,
    };
    (0..CONFIRM).any(|_| {
        let sample = |_| {
            Some(Sample {
                frame: TimeCode(0),
                center: [0; 2],
                scale_basis_points: 10_000,
                rotation_centidegrees: 0,
                confidence: 10_000,
                held: false,
                pose_carried: false,
                recovered: false,
            })
        };
        let found = recovery.observe(&image, subject, refine, sample);
        found.unwrap().is_some()
    })
}

#[test]
fn a_place_is_refused_while_others_are_unchecked() {
    assert!(!accepted_when_all_places_merge(mottled));
    assert!(accepted_when_all_places_merge(|_| 0));
}
