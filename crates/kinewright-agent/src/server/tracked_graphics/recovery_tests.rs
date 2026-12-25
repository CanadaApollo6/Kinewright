use crate::tracked_graphics::{recovered_frames, shared};

const FIRST: i64 = 10;

/// Where the card is, its angle and its size.
type Place = ([i32; 2], f64, f64);

/// A graphic of `len` frames over cards on a slowly moving textured background.
fn film(len: i32, cards: impl Fn(i32) -> Vec<Place>) -> (Document, NoopMedia, TrackGraphicArgs) {
    let (mut doc, mut media, mut args) = scene();
    doc.tracks[1].clips[0].source_range.end = TimeCode(len.into());
    media.thumbnail_frames = (0..len)
        .map(|i| {
            let mut image = blank_frame();
            for (at, pixel) in (0..).zip(image.pixels.as_chunks_mut::<4>().0) {
                pixel[..3].copy_from_slice(&speckle([at % 384 + i, at / 384]));
            }
            for (at, degrees, scale) in cards(i) {
                stamp_card(&mut image, at, degrees, scale);
            }
            (TimeCode(FIRST + i64::from(i)), image)
        })
        .collect();
    args.center = point([80, 60]);
    args.box_size = [1100, 1100];
    args.step_frames = 1;
    (doc, media, args)
}

fn point(at: [i32; 2]) -> [u16; 2] {
    [(at[0], 384), (at[1], 216)]
        .map(|(pixel, extent)| u16::try_from((pixel * 10_000 + 5000) / extent).unwrap())
}

/// Visible for four frames, gone until `back`, then moving on the other side of the picture.
fn leaves_and_returns(i: i32, back: i32) -> Vec<Place> {
    if i < 4 {
        vec![([80 + 2 * i, 60 + i], 0.0, 1.0)]
    } else if i >= back {
        vec![([290 - 3 * (i - back), 150 - (i - back)], 0.0, 1.0)]
    } else {
        Vec::new()
    }
}

/// Start the graphic on the subject, so a turn does not swing it out of range.
fn place_on_subject(doc: &mut Document) {
    let parameters = &mut doc.tracks[1].clips[0].effects[0].parameters;
    for (name, value) in [("x_percent", -29), ("y_percent", -22)] {
        parameters.insert(name.into(), ParamValue::Integer(value));
    }
}

fn held(samples: &[crate::tracked_graphics::Sample]) -> Vec<i64> {
    samples
        .iter()
        .filter(|s| s.held)
        .map(|s| s.frame.0 - FIRST)
        .collect()
}

#[test]
fn a_subject_returning_across_the_picture_is_found_without_a_click() {
    let (doc, media, args) = film(14, |i| leaves_and_returns(i, 8));
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), [4, 5, 6, 7]);
    assert_eq!(recovered_frames(&result.samples, &[]), [TimeCode(18)]);
    for (i, sample) in (0..).zip(&result.samples).filter(|(_, s)| !s.held) {
        let expected = point(leaves_and_returns(i, 8)[0].0);
        assert!(
            within_half_a_pixel(sample.center.map(i64::from), expected.map(i64::from)),
            "{sample:?}, expected {expected:?}"
        );
    }
    // The graphic stays put until the frame where the subject returns.
    assert_eq!(
        result.center_at(TimeCode(17)),
        Some(result.samples[3].center)
    );
}

#[test]
fn a_missing_subject_stays_held() {
    let (doc, media, args) = film(14, |i| leaves_and_returns(i, i32::MAX));
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), (4..14).collect::<Vec<_>>());
}

#[test]
fn a_brief_match_is_not_enough_to_leave_the_hold() {
    let (doc, media, args) = film(14, |i| {
        if i < 11 {
            leaves_and_returns(i, 8)
        } else {
            Vec::new()
        }
    });
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), (4..14).collect::<Vec<_>>());
}

#[test]
fn a_lookalike_seen_with_the_subject_keeps_the_track_held() {
    let twin = ([200, 180], 0.0, 1.0);
    let (doc, media, args) = film(14, |i| {
        let mut cards = leaves_and_returns(i, i32::MAX);
        cards.push(twin);
        cards
    });
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), (4..14).collect::<Vec<_>>());
}

#[test]
fn two_equal_candidates_keep_the_track_held() {
    let (doc, media, args) = film(14, |i| {
        let mut cards = leaves_and_returns(i, 8);
        if i >= 8 {
            cards.push(([200, 180], 0.0, 1.0));
        }
        cards
    });
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), (4..14).collect::<Vec<_>>());
}

#[test]
fn a_correction_wins_over_a_recovery() {
    let (doc, media, mut args) = film(14, |i| leaves_and_returns(i, 8));
    let clicked = [3000, 6000];
    args.corrections.push(Correction {
        frame: TimeCode(FIRST + 12),
        center: clicked,
    });
    let result = tracked(&doc, &media, &args);
    assert_eq!(
        recovered_frames(&result.samples, &args.corrections),
        [TimeCode(18)]
    );
    assert!(result.samples[12].center[0].abs_diff(clicked[0]) < 27);

    args.corrections[0].frame = TimeCode(FIRST + 8);
    let result = tracked(&doc, &media, &args);
    assert_eq!(recovered_frames(&result.samples, &args.corrections), []);
    assert!(result.samples[8].center[0].abs_diff(clicked[0]) < 27);
}

#[test]
fn a_turned_and_resized_subject_is_found_with_its_new_pose() {
    let (mut doc, media, mut args) = film(12, |i| {
        let mut cards = leaves_and_returns(i, 7);
        if i >= 7 {
            cards[0] = ([190 - i, 110], 50.0, 1.3);
        }
        cards
    });
    args.motion = TrackMotion::PositionScaleRotation;
    place_on_subject(&mut doc);
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), [4, 5, 6]);
    let back = &result.samples[7];
    assert!(back.scale_basis_points.abs_diff(13_000) < 400, "{back:?}");
    assert!(back.rotation_centidegrees.abs_diff(5000) < 300, "{back:?}");
}

#[test]
fn a_subject_returning_upside_down_does_not_spin_between_samples() {
    let (mut doc, media, mut args) = film(12, |i| {
        let mut cards = leaves_and_returns(i, 7);
        if i >= 7 {
            cards[0] = ([190 - i, 110], 174.0 + 4.0 * f64::from(i - 7), 1.0);
        }
        cards
    });
    args.motion = TrackMotion::PositionRotation;
    place_on_subject(&mut doc);
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), [4, 5, 6]);
    for pair in result.samples[7..].windows(2) {
        let [a, b] = [&pair[0], &pair[1]].map(|s| s.rotation_centidegrees);
        assert!(a.abs_diff(b) < 1000, "{pair:?}");
    }
}

#[test]
fn retracking_a_saved_path_finds_the_subject_and_moves_its_followers() {
    let (doc, media, args) = film(14, |i| leaves_and_returns(i, 8));
    // Saved by a version that held the whole gap.
    let mut lost = NoopMedia {
        thumbnail_frames: media.thumbnail_frames.clone(),
        ..NoopMedia::default()
    };
    for frame in 18..24 {
        lost.thumbnail_frames.insert(
            TimeCode(frame),
            media.thumbnail_frames[&TimeCode(16)].clone(),
        );
    }
    let mut doc = saved(doc, &lost, &args);
    let path = |doc: &Document| doc.motion_tracks["Runner"].samples.clone();
    assert_eq!(held(&path(&doc)), (4..14).collect::<Vec<_>>());
    let progress = TrackingProgress::default();
    let edit = shared::correct(&doc, &media, "Runner", &[], &progress).unwrap();
    apply_batch(&mut doc, &edit.operations).unwrap();
    assert_eq!(held(&path(&doc)), [4, 5, 6, 7]);
    let x = &doc.tracks[1].clips[0].effects[0].keyframes["x_basis_points"];
    let moved = i64::from(point([290, 150])[0]) - i64::from(args.center[0]) - 50;
    assert!(x.value_at(TimeCode(8)).unwrap().abs_diff(moved) <= 13);
    assert_eq!(x.value_at(TimeCode(7)), x.value_at(TimeCode(3)));
}
