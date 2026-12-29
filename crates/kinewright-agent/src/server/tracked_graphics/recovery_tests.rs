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
    assert_eq!(recovered_frames(&result.samples), [TimeCode(18)]);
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
fn a_nearby_fourth_match_confirms_the_first_three_distant_matches() {
    let position = |i| [150 - 10 * (i - 8), 66];
    let (doc, media, args) = film(12, |i| {
        if i < 8 {
            leaves_and_returns(i, 8)
        } else {
            vec![(position(i), 0.0, 1.0)]
        }
    });
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), [4, 5, 6, 7]);
    assert_eq!(recovered_frames(&result.samples), [TimeCode(FIRST + 8)]);
    for (i, sample) in (8..).zip(&result.samples[8..]) {
        assert!(within_half_a_pixel(
            sample.center.map(i64::from),
            point(position(i)).map(i64::from),
        ));
    }
}

#[test]
fn a_nearby_return_after_a_loss_must_beat_a_distant_copy() {
    for duplicate in [false, true] {
        let (doc, media, args) = film(14, |i| {
            let mut cards = leaves_and_returns(i, if duplicate { 8 } else { i32::MAX });
            if i >= 8 {
                cards.push(([100 + i, 70], 0.0, 1.0));
            }
            cards
        });
        let result = tracked(&doc, &media, &args);
        let until = if duplicate { 14 } else { 8 };
        assert_eq!(held(&result.samples), (4..until).collect::<Vec<_>>());
        assert_eq!(recovered_frames(&result.samples), []);
    }
}

#[test]
fn a_return_just_beyond_local_reach_uses_the_closer_match() {
    for (trail, angle, scale) in [(0, 0.0, 1.0), (3, 12.0, 0.88)] {
        let back = 8 + trail;
        let (doc, media, args) = film(back + 1, |i| match i {
            0..8 => leaves_and_returns(i, i32::MAX),
            _ if i < back => vec![([125 + 12 * (back - i), 66], 0.0, 1.0)],
            _ => vec![([126, 66], angle, scale)],
        });
        let result = tracked(&doc, &media, &args);
        assert_eq!(
            held(&result.samples),
            (4..i64::from(back)).collect::<Vec<_>>()
        );
        assert_eq!(recovered_frames(&result.samples), []);
        let last = result.samples.last().unwrap();
        let expected = point([126, 66]);
        assert!(last.center[0].abs_diff(expected[0]) <= 13, "{last:?}");
        assert!(last.center[1].abs_diff(expected[1]) <= 92, "{last:?}");
    }
}

#[test]
fn a_nearby_match_between_two_equal_positions_cannot_choose_for_them() {
    let (doc, mut media, args) = film(9, |_| Vec::new());
    let stripes = |center: usize, half_height: usize| {
        let mut image = blank_frame();
        for y in 60 - half_height..=60 + half_height {
            for x in center - 23..=center + 23 {
                let rgb = if x < center - 12 {
                    [230, 55, 75]
                } else if x < center + 2 {
                    [20, 200, 110]
                } else {
                    [220, 200, 245]
                };
                let index = (y * 384 + x) * 4;
                image.pixels[index..index + 3].copy_from_slice(&rgb);
            }
        }
        image
    };
    for (frame, image) in &mut media.thumbnail_frames {
        *image = if frame.0 < FIRST + 4 {
            stripes(80, 13)
        } else {
            blank_frame()
        };
    }
    for (height, ambiguous) in [(16, false), (19, true)] {
        media
            .thumbnail_frames
            .insert(TimeCode(FIRST + 8), stripes(120, height));
        let result = tracked(&doc, &media, &args);
        assert_eq!(
            held(&result.samples),
            (4..if ambiguous { 9 } else { 8 }).collect::<Vec<_>>()
        );
    }
}

#[test]
fn a_stray_distant_match_does_not_delay_or_mark_a_separate_nearby_return() {
    for (strays, duration) in [(1, 1), (3, 4)] {
        let back = 8 + strays;
        let (doc, media, args) = film(back + duration, |i| {
            if i < back {
                leaves_and_returns(i, 8)
            } else {
                vec![([100 + i, 70], 0.0, 1.0)]
            }
        });
        let result = tracked(&doc, &media, &args);
        assert_eq!(
            held(&result.samples),
            (4..i64::from(back)).collect::<Vec<_>>()
        );
        assert_eq!(recovered_frames(&result.samples), []);
        let first = &result.samples[usize::try_from(back).unwrap()];
        assert!(within_half_a_pixel(
            first.center.map(i64::from),
            point([100 + back, 70]).map(i64::from),
        ));
    }
}

#[test]
fn a_copy_in_the_first_or_last_trusted_picture_blocks_a_nearby_return() {
    for seen in [0, 3] {
        let (doc, media, args) = film(12, |i| {
            let mut cards = leaves_and_returns(i, i32::MAX);
            if i == seen {
                cards.push(([250, 150], 0.0, 1.0));
            }
            if i >= 8 {
                cards.push(([100 + i, 70], 0.0, 1.0));
            }
            cards
        });
        let result = tracked(&doc, &media, &args);
        assert_eq!(held(&result.samples), (4..12).collect::<Vec<_>>());
    }
}

#[test]
fn a_weaker_nearby_match_cannot_hide_a_clear_distant_return() {
    for distant in [false, true] {
        let (doc, media, args) = film(16, |i| {
            let mut cards = leaves_and_returns(i, if distant { 8 } else { i32::MAX });
            if i >= 8 {
                let turn = if i == 11 { 0.0 } else { 10.0 };
                cards.push(([100 + i, 70], turn, 1.0));
            }
            cards
        });
        let result = tracked(&doc, &media, &args);
        if !distant {
            assert_eq!(held(&result.samples), [4, 5, 6, 7]);
            assert_eq!(recovered_frames(&result.samples), []);
            continue;
        }
        assert_eq!(held(&result.samples), (4..12).collect::<Vec<_>>());
        assert_eq!(recovered_frames(&result.samples), [TimeCode(FIRST + 12)]);
        for (i, sample) in (12..).zip(&result.samples[12..]) {
            assert!(within_half_a_pixel(
                sample.center.map(i64::from),
                point(leaves_and_returns(i, 8)[0].0).map(i64::from),
            ));
        }
    }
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
    assert_eq!(recovered_frames(&result.samples), [TimeCode(18)]);
    assert!(result.samples[12].center[0].abs_diff(clicked[0]) < 27);

    args.corrections[0].frame = TimeCode(FIRST + 8);
    let result = tracked(&doc, &media, &args);
    assert_eq!(recovered_frames(&result.samples), []);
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

/// The subject comes back upside down for three frames, then across the picture at its first angle.
#[test]
fn a_dropped_trail_does_not_carry_its_turn_into_the_next_one() {
    let (mut doc, media, mut args) = film(14, |i| {
        let mut cards = leaves_and_returns(i, 6);
        match i {
            6..9 => cards[0] = ([190 - i, 110], 166.0 + 16.0 * f64::from(i - 6), 1.0),
            9.. => cards[0] = ([290 - i, 150], 3.0 * f64::from(i - 9), 1.0),
            _ => {}
        }
        cards
    });
    args.motion = TrackMotion::PositionRotation;
    place_on_subject(&mut doc);
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), [4, 5, 6, 7, 8]);
    for (i, sample) in (0..).zip(&result.samples[9..]) {
        let expected = 300 * i;
        assert!(
            sample.rotation_centidegrees.abs_diff(expected) < 300,
            "{sample:?}, expected {expected}"
        );
    }
}

/// The subject shrinks to `size` over eight frames, leaves, and `after` is shown from frame 12.
fn shrinks_away(size: f64, after: Option<f64>) -> (Document, NoopMedia, TrackGraphicArgs) {
    let (mut doc, media, mut args) = film(20, |i| {
        if i < 8 {
            let scale = size.powf(f64::from(i) / 7.0);
            vec![([80 + 2 * i, 60 + i], 0.0, scale)]
        } else if let (12.., Some(scale)) = (i, after) {
            vec![([290 - 2 * (i - 12), 150], 0.0, scale)]
        } else {
            Vec::new()
        }
    });
    args.motion = TrackMotion::PositionScale;
    place_on_subject(&mut doc);
    (doc, media, args)
}

#[test]
fn a_shrunken_subject_is_not_matched_to_a_speck() {
    // The box is 24 pixels high, so 10 when the subject leaves and 7 on the speck.
    let (doc, media, args) = shrinks_away(0.4, Some(0.3));
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), (8..20).collect::<Vec<_>>());

    let (doc, media, args) = shrinks_away(0.4, Some(0.4));
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), (8..12).collect::<Vec<_>>());
}

#[test]
fn a_subject_lost_as_a_speck_stays_held() {
    let (doc, media, args) = shrinks_away(0.3, Some(0.4));
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), (8..20).collect::<Vec<_>>());
}

#[test]
fn a_subject_returning_at_the_bottom_edge_of_a_wide_picture_is_found() {
    let row = |i| if i < 4 { 60 + i } else { 151 };
    let (doc, mut media, mut args) = film(14, |i| {
        let mut cards = leaves_and_returns(i, 8);
        for card in &mut cards {
            card.0[1] = row(i);
        }
        cards
    });
    for image in media.thumbnail_frames.values_mut() {
        image.height = 162;
        image.pixels.truncate(384 * 162 * 4);
    }
    let y = |row: i32| u16::try_from((row * 10_000 + 5000) / 162).unwrap();
    args.center[1] = y(60);
    args.box_size = [1100, 1300];
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), [4, 5, 6, 7]);
    for sample in &result.samples[8..] {
        assert!(sample.center[1].abs_diff(y(151)) <= 31, "{sample:?}");
    }
}

#[test]
fn only_a_search_of_the_whole_picture_counts_as_a_recovery() {
    // Covered for one frame, then in view again where it was.
    let (doc, media, args) = film(14, |i| match i {
        6 => Vec::new(),
        _ => vec![([80 + 2 * i, 60 + i], 0.0, 1.0)],
    });
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), [6]);
    assert_eq!(recovered_frames(&result.samples), []);

    // Back in the same place, but turned too far to follow without a search.
    let (mut doc, media, mut args) = film(14, |i| match i {
        4..7 => Vec::new(),
        _ => vec![([80, 60], if i < 4 { 0.0 } else { 90.0 }, 1.0)],
    });
    args.motion = TrackMotion::PositionRotation;
    place_on_subject(&mut doc);
    let result = tracked(&doc, &media, &args);
    assert_eq!(held(&result.samples), [4, 5, 6]);
    assert_eq!(recovered_frames(&result.samples), [TimeCode(17)]);
}
