//! Copies at a new length, checked frame by frame against the original.

use kinewright_core::{MAX_KEY_FRAME_OFFSET, ProtectedFrames};

use super::*;

const NAME: ClipId = ClipId(2);

/// A shot called "Card" with one video track for each layer, numbered from 2.
fn card(layers: impl IntoIterator<Item = Operation>) -> Document {
    let mut document = Document::default();
    let mut operations = vec![
        lane(1, TrackKind::Video, "Main"),
        Operation::AddComposite {
            composite: CARD,
            name: "Card".to_owned(),
        },
    ];
    operations.extend(layers.into_iter().map(|step| step.inside(CARD)));
    apply_batch(&mut document, &operations).unwrap();
    document
}

fn tracks(count: u64) -> impl Iterator<Item = Operation> {
    (2..2 + count).map(|id| lane(id, TrackKind::Video, "Layer"))
}

fn still_title(track: u64, at: i64, duration: i64) -> Operation {
    words(track, at, duration, Title::default())
}

fn animate(clip: ClipId, keys: &[(i64, i64)]) -> Operation {
    Operation::AddEffect {
        clip,
        effect: effect(clip.0, "transform", "x_percent", keys),
    }
}

/// A still title over a bar with these keys, both 60 frames long.
fn moving_bar(keys: &[(i64, i64)]) -> Document {
    card(tracks(2).chain([
        solid(2, 0, 60, TEAL),
        still_title(3, 0, 60),
        animate(BAR, keys),
    ]))
}

/// The interview lower third: the bar slides in and out on ordinary keys, and
/// the name appears by word and fades out.
fn lower_third() -> Document {
    let mut reveal = curve(&[(0, 0), (6, 1), (14, 2)]);
    reveal.keyframes[0].interpolation = KeyframeInterpolation::Hold;
    card(tracks(2).chain([
        solid(2, 0, 70, TEAL),
        words(
            3,
            0,
            70,
            Title {
                text: "GUEST NAME".to_owned(),
                background_scrim: false,
                fade_in_frames: TimeCode(8),
                fade_out_frames: TimeCode(12),
                words_revealed_curve: Some(Box::new(reveal)),
                ..Title::default()
            },
        ),
        animate(BAR, &[(0, 75), (7, 28), (62, 28), (69, 75)]),
    ]))
}

/// A result card: two plates and two titles come in one after another and
/// leave together. The plates fade on keys fitted to the length of the layer.
fn result_card() -> Document {
    let title = || Title {
        fade_in_frames: TimeCode(8),
        fade_out_frames: TimeCode(10),
        ..Title::default()
    };
    let plate = |clip: u64, length: i64| {
        let mut fade = effect(
            9,
            "opacity",
            "percent",
            &[(length - 10, 100), (length - 1, 0)],
        );
        fit(&mut fade, 0, 9, length);
        [
            animate(ClipId(clip), &[(0, -92), (14, 8)]),
            Operation::AddEffect {
                clip: ClipId(clip),
                effect: fade,
            },
        ]
    };
    card(
        tracks(4)
            .chain([
                solid(2, 0, 300, TEAL),
                solid(3, 5, 295, RED),
                words(4, 12, 288, title()),
                words(5, 22, 278, title()),
            ])
            .chain(plate(1, 300))
            .chain(plate(2, 295)),
    )
}

fn fit(effect: &mut Effect, intro: i64, outro: i64, length: i64) {
    for curve in effect.keyframes.values_mut() {
        let protected = ProtectedFrames { intro, outro };
        curve
            .fit_motion(protected, TimeCode(length), TimeCode(length))
            .unwrap();
    }
}

fn found(document: &Document) -> Result<(i64, i64, i64), String> {
    let hold = hold(document.composite(CARD).unwrap())?;
    Ok((hold.start.0, hold.end.0, hold.minimum_duration.0))
}

fn at_length(document: &Document, duration: i64) -> Result<Plan, String> {
    plan(
        document,
        CARD,
        "Copy",
        TimeCode(100),
        None,
        &[],
        Some(TimeCode(duration)),
    )
}

/// What each track shows at one frame. Fades and transitions become the number
/// of frames that they have run or have left.
pub(super) fn shown(shot: &CompositeShot, frame: i64) -> Vec<Option<Clip>> {
    let at = |clip: &Clip| {
        let local = frame - clip.timeline_start.0;
        let length = clip.source_range.end.0 - clip.source_range.start.0;
        (0..length).contains(&local).then_some((local, length))
    };
    let ramp = |frames: TimeCode, run: i64| TimeCode(run.min((frames.0 - 1).max(0)));
    video_tracks(shot)
        .map(|track| {
            let clip = track.clips.iter().find(|clip| at(clip).is_some())?;
            let (local, length) = at(clip)?;
            let frame = TimeCode(local);
            let mut clip = Clip {
                id: ClipId(0),
                timeline_start: TimeCode(0),
                source_range: TimeCode(0)..TimeCode(1),
                enabled: clip.is_enabled_at(frame),
                enabled_curve: None,
                ..clip.clone()
            };
            clip.effects = clip.effects.iter().map(|e| e.evaluated_at(frame)).collect();
            if let Some(transition) = &mut clip.transition_in {
                transition.duration = ramp(transition.duration, local);
            }
            if let ClipContent::Title(title) = &mut clip.content {
                *title = title.evaluated_at(frame, TimeCode(length));
                // Moves are kept by their distance from both ends, so compare
                // where each letter is.
                let lines = kinewright_core::title_layout(title, (1_920, 1_080))
                    .unwrap()
                    .lines;
                if let Some(pieces) = title.text_pieces(&lines) {
                    title.text = format!("{pieces:?}");
                    title.lettering = None;
                }
                *title = std::mem::take(title).settled((1_920, 1_080));
                title.fade_in_frames = ramp(title.fade_in_frames, local);
                title.fade_out_frames = ramp(title.fade_out_frames, length - 1 - local);
            }
            Some(clip)
        })
        .collect()
}

/// Copy the card at a new length. Every frame of the copy has to look like the
/// same frame of the original, counted from the start before the change and from
/// the end after it, with only the last still frame repeated.
fn checked(document: &Document, duration: i64) -> Document {
    let plan = at_length(document, duration).unwrap();
    assert_eq!(plan.duration, TimeCode(duration));
    let after = applied(document, &plan);
    after.validate().unwrap();
    assert_eq!(after.composite(CARD), document.composite(CARD));

    let original = document.composite(CARD).unwrap();
    let made = after.composite(plan.composite).unwrap();
    let shown_for = after.clip(plan.clip).unwrap();
    assert_eq!(made.duration, TimeCode(duration));
    assert_eq!(shown_for.source_range, TimeCode(0)..TimeCode(duration));

    let (_, end, _) = found(document).unwrap();
    let change = duration - original.duration.0;
    for frame in 0..duration {
        let expected = if frame >= end + change {
            frame - change
        } else {
            frame.min(end - 1)
        };
        assert_eq!(
            shown(made, frame),
            shown(original, expected),
            "frame {frame} of {duration}"
        );
    }
    after
}

fn positions(document: &Document, track: usize, effect: usize) -> Vec<i64> {
    let shot = document.composites.last().unwrap();
    let curve = shot.tracks[track].clips[0].effects[effect]
        .keyframes
        .values();
    curve
        .flat_map(|curve| curve.keyframes.iter().map(|key| key.at.0))
        .collect()
}

#[test]
fn a_plain_exit_stays_at_the_end_with_the_fade() {
    let document = lower_third();
    assert_eq!(found(&document), Ok((14, 58, 27)));
    for (duration, exit) in [(27, [19, 26]), (50, [42, 49]), (100, [92, 99])] {
        let after = checked(&document, duration);
        assert_eq!(positions(&after, 0, 0), [0, 7, exit[0], exit[1]]);
    }
}

#[test]
fn the_shortest_copy_can_be_made_long_again() {
    let mut document = lower_third();
    let short = at_length(&document, 27).unwrap();
    document = applied(&document, &short);
    let long = plan(
        &document,
        short.composite,
        "Long",
        TimeCode(200),
        None,
        &[],
        Some(TimeCode(70)),
    )
    .unwrap();
    let after = applied(&document, &long);
    assert_eq!(look(&after, long.composite), look(&after, CARD));
}

#[test]
fn a_staggered_card_matches_trimming_its_layers() {
    let document = result_card();
    assert_eq!(found(&document), Ok((29, 290, 40)));
    checked(&document, 40);
    checked(&document, 360);

    let after = checked(&document, 240);
    let mut trimmed = document.clone();
    for (clip, length) in [(1, 240), (2, 235), (3, 228), (4, 218)] {
        Operation::TrimClip {
            clip: ClipId(clip),
            new_source: TimeCode(0)..TimeCode(length),
        }
        .inside(CARD)
        .apply(&mut trimmed)
        .unwrap();
    }
    let trimmed = trimmed.composite(CARD).unwrap();
    let made = after.composites.last().unwrap();
    for frame in 0..240 {
        assert_eq!(shown(made, frame), shown(trimmed, frame));
    }
}

#[test]
fn fitted_keys_still_follow_a_later_trim_of_the_copy() {
    let mut after = checked(&result_card(), 240);
    let made = after.composites.last().unwrap();
    let (shot, plate) = (made.id, made.tracks[0].clips[0].id);
    Operation::TrimClip {
        clip: plate,
        new_source: TimeCode(0)..TimeCode(200),
    }
    .inside(shot)
    .apply(&mut after)
    .unwrap();
    assert_eq!(positions(&after, 0, 1), [190, 199]);
}

#[test]
fn protected_frames_limit_a_shorter_copy() {
    let mut document = moving_bar(&[(0, 0), (10, 50), (50, 50), (59, 0)]);
    fit(&mut layer(&mut document, BAR).effects[0], 20, 25, 60);
    // The keys alone would allow 21 frames.
    assert_eq!(found(&document), Ok((10, 50, 47)));
    let refused = at_length(&document, 46).unwrap_err();
    assert!(refused.contains("Layer 1 protects 45 frames"), "{refused}");
    assert!(refused.contains("at least 47 frames"), "{refused}");

    let mut after = checked(&document, 47);
    let made = after.composites.last().unwrap();
    let (shot, bar) = (made.id, made.tracks[0].clips[0].id);
    Operation::TrimClip {
        clip: bar,
        new_source: TimeCode(0)..TimeCode(60),
    }
    .inside(shot)
    .apply(&mut after)
    .unwrap();
    assert_eq!(positions(&after, 0, 0), [0, 10, 50, 59]);
}

#[test]
fn a_pause_inside_a_protected_entrance_or_exit_is_not_the_hold() {
    for (keys, plain, (intro, outro), protected) in [
        (
            [(0, 0), (5, 50), (35, 50), (40, 100)],
            (5, 35, 31),
            (40, 0),
            (40, 60, 42),
        ),
        (
            [(19, 0), (24, 50), (54, 50), (59, 0)],
            (24, 54, 31),
            (0, 40),
            (0, 19, 42),
        ),
    ] {
        let mut document = moving_bar(&keys);
        assert_eq!(found(&document), Ok(plain));
        fit(&mut layer(&mut document, BAR).effects[0], intro, outro, 60);
        assert_eq!(found(&document), Ok(protected));
        checked(&document, 80);
    }
}

#[test]
fn a_single_fitted_value_can_shrink_to_one_frame_and_grow_again() {
    let mut document = moving_bar(&[(0, 50)]);
    fit(&mut layer(&mut document, BAR).effects[0], 0, 0, 60);
    assert_eq!(found(&document), Ok((0, 60, 1)));
    let short = checked(&document, 1);
    let source = short.composites.last().unwrap().id;
    let long = plan(
        &short,
        source,
        "Long",
        TimeCode(200),
        None,
        &[],
        Some(TimeCode(60)),
    )
    .unwrap();
    let after = applied(&short, &long);
    assert_eq!(look(&after, long.composite), look(&document, CARD));
}

#[test]
fn a_fitted_entrance_with_no_protection_keeps_its_speed() {
    let mut document = moving_bar(&[(0, 0), (14, 50)]);
    fit(&mut layer(&mut document, BAR).effects[0], 0, 0, 60);
    assert_eq!(found(&document), Ok((14, 60, 16)));
    for duration in [16, 30, 120] {
        assert_eq!(positions(&checked(&document, duration), 0, 0), [0, 14]);
    }
}

#[test]
fn a_shorter_copy_keeps_interior_keys_between_the_protected_ends() {
    for (keys, intro, outro, trimmed) in [
        ([(0, 0), (15, 50)], 0, 20, [0, 37]),
        ([(44, 50), (59, 0)], 20, 0, [22, 59]),
    ] {
        let mut document = moving_bar(&keys);
        fit(&mut layer(&mut document, BAR).effects[0], intro, outro, 60);
        assert_eq!(found(&document).unwrap().2, 37);
        assert!(at_length(&document, 36).is_err());
        let mut after = checked(&document, 37);
        let made = after.composites.last().unwrap();
        let (shot, bar) = (made.id, made.tracks[0].clips[0].id);
        let long = plan(
            &after,
            shot,
            "Long",
            TimeCode(200),
            None,
            &[],
            Some(TimeCode(60)),
        )
        .unwrap();
        assert_eq!(
            positions(&applied(&after, &long), 0, 0),
            keys.map(|(at, _)| at)
        );

        // On an ordinary trim the interior key must still scale with the
        // unprotected span, rather than sticking to the opposite end.
        Operation::TrimClip {
            clip: bar,
            new_source: TimeCode(0)..TimeCode(60),
        }
        .inside(shot)
        .apply(&mut after)
        .unwrap();
        assert_eq!(positions(&after, 0, 0), trimmed);
    }
}

#[test]
fn early_and_late_layers_keep_their_length() {
    let document = card(tracks(4).chain([
        still_title(2, 0, 90),
        solid(3, 0, 8, TEAL),
        solid(3, 80, 10, RED),
        solid(4, 0, 30, TEAL),
        solid(4, 30, 60, RED),
        solid(5, 4, 86, TEAL),
        animate(ClipId(2), &[(0, 0), (7, 9)]),
        animate(ClipId(3), &[(0, 9), (9, 0)]),
        Operation::AddTransition {
            clip: ClipId(5),
            transition: Transition {
                name: "crossfade".to_owned(),
                duration: TimeCode(12),
            },
        },
    ]));
    assert_eq!(found(&document), Ok((41, 80, 52)));
    for duration in [52, 70, 140] {
        let after = checked(&document, duration);
        let made = after.composites.last().unwrap();
        let place = |track: usize, clip: usize| {
            let clip = &made.tracks[track].clips[clip];
            (clip.timeline_start.0, clip.source_range.end.0)
        };
        assert_eq!(place(1, 0), (0, 8));
        assert_eq!(place(1, 1), (duration - 10, 10));
        assert_eq!(place(2, 0), (0, 30));
        assert_eq!(place(2, 1), (30, duration - 30));
    }
}

#[test]
fn a_held_value_is_still_until_its_next_key() {
    let mut document = moving_bar(&[(0, 0), (20, 50), (59, 0)]);
    assert!(found(&document).is_err());
    for curve in layer(&mut document, BAR).effects[0].keyframes.values_mut() {
        for key in &mut curve.keyframes {
            key.interpolation = KeyframeInterpolation::Hold;
        }
    }
    assert_eq!(found(&document), Ok((20, 59, 22)));
    checked(&document, 22);
    checked(&document, 90);
}

#[test]
fn the_later_of_two_equal_holds_is_used() {
    let document = moving_bar(&[(0, 0), (10, 50), (30, 50), (35, 70), (55, 70), (59, 0)]);
    assert_eq!(found(&document), Ok((35, 55, 41)));
    checked(&document, 41);
}

#[test]
fn switches_split_a_hold_and_a_title_has_to_be_on() {
    let mut document = moving_bar(&[(0, 0), (10, 50)]);
    let on = |keys| {
        let mut on = curve(keys);
        for key in &mut on.keyframes {
            key.interpolation = KeyframeInterpolation::Hold;
        }
        Some(on)
    };
    layer(&mut document, BAR).effects[0].enabled_curve = on(&[(0, 1), (55, 0)]);
    layer(&mut document, BAR).enabled_curve = on(&[(0, 1), (57, 0)]).map(Box::new);
    assert_eq!(found(&document), Ok((10, 55, 16)));
    layer(&mut document, NAME).enabled_curve = on(&[(0, 0), (40, 1)]).map(Box::new);
    assert_eq!(found(&document), Ok((40, 55, 46)));
    checked(&document, 50);
    // Switched off before the layer starts to show, so it is never on.
    layer(&mut document, NAME).enabled_curve = Some(Box::new(curve(&[(-20, 1), (4, 0)])));
    assert_eq!(found(&document), Ok((10, 55, 16)));
}

#[test]
fn a_longer_pause_before_the_last_word_is_not_the_hold() {
    let mut reveal = curve(&[(0, 1), (40, 2)]);
    reveal.keyframes[0].interpolation = KeyframeInterpolation::Hold;
    let mut document = card(tracks(1).chain([words(
        2,
        0,
        60,
        Title {
            text: "Two words".to_owned(),
            words_revealed_curve: Some(Box::new(reveal)),
            ..Title::default()
        },
    )]));
    assert_eq!(found(&document), Ok((40, 60, 41)));
    checked(&document, 45);

    // The original has one word. Only the replacement needs the second key.
    let ClipContent::Title(title) = &mut layer(&mut document, ClipId(1)).content else {
        unreachable!()
    };
    title.text = "Ada".to_owned();
    assert_eq!(found(&document), Ok((0, 40, 21)));
    for duration in [100, 45] {
        let copy = plan(
            &document,
            CARD,
            "Guest",
            TimeCode(100),
            None,
            &[title_text(ClipId(1), "Ada Lovelace")],
            Some(TimeCode(duration)),
        )
        .unwrap();
        let after = applied(&document, &copy);
        let title = after.composite(copy.composite).unwrap().tracks[0].clips[0]
            .content
            .title()
            .unwrap();
        assert_eq!(
            title
                .evaluated_at(TimeCode(39), TimeCode(duration))
                .words_revealed,
            1
        );
        assert_eq!(
            title
                .evaluated_at(TimeCode(40), TimeCode(duration))
                .revealed_characters(),
            None
        );
    }
}

#[test]
fn a_layer_beyond_the_shot_cannot_extend_its_hold() {
    let mut document = card(tracks(1).chain([still_title(2, 0, 60)]));
    document.composites[0].duration = TimeCode(20);
    assert!(found(&document).is_err());
}

#[test]
fn markers_stay_before_the_change_and_move_after_it() {
    let marker = |id, at, label: &str| Operation::AddMarker {
        marker: Marker {
            id: MarkerId(id),
            position: TimeCode(at),
            label: label.to_owned(),
            color_token: 0,
        },
    };
    let mut document = lower_third();
    for step in [
        marker(1, 3, "In"),
        marker(2, 30, "Read by here"),
        marker(3, 58, "Out"),
    ] {
        step.inside(CARD).apply(&mut document).unwrap();
    }
    assert_eq!(found(&document), Ok((14, 58, 43)));
    let refused = at_length(&document, 42).unwrap_err();
    assert_eq!(
        refused,
        "Marker “Read by here” is in the still part, so this copy needs at least 43 frames."
    );
    for (duration, last) in [(43, 31), (100, 88)] {
        let after = checked(&document, duration);
        let markers = &after.composites.last().unwrap().markers;
        let positions: Vec<_> = markers.iter().map(|marker| marker.position.0).collect();
        assert_eq!(positions, [3, 30, last]);
    }
}

#[test]
fn a_graphic_with_no_hold_only_keeps_its_length() {
    let drift = moving_bar(&[(0, 0), (30, 20), (59, 50)]);
    let turns = card(tracks(2).chain([
        still_title(2, 0, 30),
        still_title(3, 30, 30),
        solid(3, 0, 30, TEAL),
    ]));
    let partial = card(tracks(1).chain([words(
        2,
        0,
        60,
        Title {
            text: "Two words".to_owned(),
            words_revealed: 1,
            ..Title::default()
        },
    )]));
    for (document, reason) in [
        (drift, "Layer 1 moves from the first frame to the last"),
        (turns, "never all on screen"),
        (partial, "never all on screen"),
    ] {
        let refused = found(&document).unwrap_err();
        assert!(refused.contains(reason), "{refused}");
        assert!(refused.ends_with("Keep 60 frames."), "{refused}");
        for duration in [59, 61] {
            assert_eq!(at_length(&document, duration).unwrap_err(), refused);
        }
        let same = at_length(&document, 60).unwrap();
        let plain = copy(&document, "Copy", &[]).unwrap();
        assert_eq!(same.operations, plain.operations);
        assert_eq!(same.duration, TimeCode(60));
    }
}

#[test]
fn a_title_that_is_switched_off_does_not_limit_the_hold() {
    let mut document = card(tracks(2).chain([still_title(2, 0, 60), still_title(3, 0, 5)]));
    assert_eq!(found(&document), Ok((0, 5, 56)));
    layer(&mut document, NAME).enabled = false;
    assert_eq!(found(&document), Ok((5, 60, 6)));
    checked(&document, 20);
}

#[test]
fn lengths_out_of_range_are_refused() {
    let document = lower_third();
    for duration in [i64::MIN, -1, 0, 26] {
        assert_eq!(
            at_length(&document, duration).unwrap_err(),
            "“Card” needs at least 27 frames. Its opening and ending use the rest."
        );
    }
    let refused = at_length(&document, MAX_KEY_FRAME_OFFSET + 2).unwrap_err();
    assert!(refused.contains("Layer 1 cannot keep"), "{refused}");
    let refused = at_length(&document, i64::MAX).unwrap_err();
    assert!(refused.contains("Layer 1 cannot keep"), "{refused}");

    // With no keys to move, only the end of the timeline limits a copy.
    let plain = card(tracks(1).chain([still_title(2, 0, 60)]));
    let refused = at_length(&plain, i64::MAX).unwrap_err();
    assert!(refused.contains("last timeline frame"), "{refused}");
    let longest = at_length(&plain, i64::MAX - 100).unwrap();
    applied(&plain, &longest).validate().unwrap();
}

#[test]
fn the_new_length_decides_whether_a_track_is_free() {
    let mut document = lower_third();
    solid(1, 150, 10, TEAL).apply(&mut document).unwrap();
    assert!(!at_length(&document, 50).unwrap().creates_track);
    assert!(at_length(&document, 51).unwrap().creates_track);
}

#[test]
fn new_words_are_all_shown_in_a_shorter_copy() {
    let document = lower_third();
    let plan = plan(
        &document,
        CARD,
        "Copy",
        TimeCode(100),
        None,
        &[title_text(NAME, "Rear Admiral Grace Hopper")],
        Some(TimeCode(27)),
    )
    .unwrap();
    let after = applied(&document, &plan);
    let made = after.composite(plan.composite).unwrap();
    let ClipContent::Title(title) = &made.tracks[1].clips[0].content else {
        panic!("the name is a title");
    };
    let reveal = title.words_revealed_curve.as_ref().unwrap();
    assert_eq!(reveal.value_at(TimeCode(14)), Some(4));
}

/// A name that arrives by letter and leaves by word, both 4 frames a unit.
fn moving_name(text: &str) -> Document {
    let play = |unit| kinewright_core::TextMove {
        unit,
        order: kinewright_core::TextOrder::Forwards,
        delay_hundredths: 100,
        length_frames: 4,
        offsets: kinewright_core::TextOffsets {
            opacity_percent: 0,
            ..kinewright_core::TextOffsets::REST
        },
        easing: KeyframeInterpolation::Linear,
    };
    card(tracks(1).chain([words(
        2,
        0,
        60,
        Title {
            text: text.to_owned(),
            lettering: Some(Box::new(kinewright_core::Lettering {
                entrance: Some(play(kinewright_core::TextUnit::Letter)),
                exit: Some(play(kinewright_core::TextUnit::Word)),
                ..kinewright_core::Lettering::default()
            })),
            ..Title::default()
        },
    )]))
}

#[test]
fn letters_that_arrive_and_leave_stay_whole_at_every_length() {
    // Five letters take 8 frames to arrive, and two words take 5 to leave.
    let document = moving_name("Ada Lo");
    assert_eq!(found(&document), Ok((8, 55, 14)));
    for duration in [14, 20, 60, 200] {
        checked(&document, duration);
    }
    assert!(at_length(&document, 13).is_err());
}

#[test]
fn a_longer_name_takes_its_own_time_to_arrive() {
    let document = moving_name("Ada");
    assert_eq!(found(&document), Ok((6, 56, 11)));
    let shot = document.composite(CARD).unwrap();
    let hold = hold_with_fields(shot, &[title_text(ClipId(1), "Ada King Lovelace")]).unwrap();
    // Fifteen letters and three words.
    assert_eq!((hold.start, hold.end), (TimeCode(18), TimeCode(54)));

    // Too many letters for 60 frames, so no part of the copy is still.
    let long = "a".repeat(80);
    assert!(hold_with_fields(shot, &[title_text(ClipId(1), &long)]).is_err());
}

/// A move by line counts the lines the picture really has, so a copy is not
/// refused for lines that the text might have at another size.
#[test]
fn a_move_by_line_counts_the_lines_of_this_picture() {
    let line = kinewright_core::TextMove {
        unit: kinewright_core::TextUnit::Line,
        order: kinewright_core::TextOrder::Forwards,
        delay_hundredths: 200,
        length_frames: 6,
        offsets: kinewright_core::TextOffsets {
            opacity_percent: 0,
            ..kinewright_core::TextOffsets::REST
        },
        easing: KeyframeInterpolation::Linear,
    };
    let mut title = kinewright_core::CaptionPreset::Social.title("Hello world today");
    title.lettering = Some(Box::new(kinewright_core::Lettering {
        entrance: Some(line),
        exit: Some(line),
        ..kinewright_core::Lettering::default()
    }));
    let document = card(tracks(1).chain([words(2, 0, 30, title)]));
    // One line: six frames in and six frames out.
    assert_eq!(found(&document), Ok((6, 24, 13)));
    checked(&document, 60);
}

#[test]
fn letter_spacing_keys_move_with_the_part_they_are_in() {
    let mut document = moving_name("Ada");
    let ClipContent::Title(title) = &mut layer(&mut document, ClipId(1)).content else {
        unreachable!()
    };
    title.lettering = Some(Box::new(kinewright_core::Lettering {
        spacing_curve: Some(curve(&[(0, 400), (10, 0), (50, 0), (59, 400)])),
        ..kinewright_core::Lettering::default()
    }));
    assert_eq!(found(&document), Ok((10, 50, 21)));
    checked(&document, 21);
    checked(&document, 90);
}

#[test]
fn retimed_arrow_and_title_keep_their_own_parent_and_named_fields() {
    use kinewright_core::{SHAPE_DRAWN, SHAPE_EFFECT, ShapeKind};

    let mut document = card(tracks(2).chain([
        Operation::AddShapeClip {
            track: TrackId(2),
            timeline_start: TimeCode::ZERO,
            duration: TimeCode(60),
            shape: ShapeKind::ARROW,
            effects: vec![effect(
                1,
                SHAPE_EFFECT,
                SHAPE_DRAWN,
                &[(50, 10_000), (59, 0)],
            )],
        },
        still_title(3, 0, 60),
        Operation::SetClipParent {
            clip: NAME,
            parent: Some(BAR),
            keep_at: None,
            offset: None,
        },
    ]));
    let names = |arrow, title| [(arrow, "Accent"), (title, "Label")];
    choose(&mut document, &names(BAR, NAME));
    let mut source = CARD;
    for (name, at, length, color) in [("Ada", 100, 80, TEAL), ("Bo", 200, 40, RED)] {
        let shot = document.composite(source).unwrap();
        let edits = |clip, title| [Field::Color { clip, value: color }, title_text(title, name)];
        let changes = edits(
            named_part(shot, "Accent").unwrap().clip,
            named_part(shot, "Label").unwrap().clip,
        );
        let copy = plan(
            &document,
            source,
            name,
            TimeCode(at),
            None,
            &changes,
            Some(TimeCode(length)),
        )
        .unwrap();
        let after = applied(&document, &copy);
        after.validate().unwrap();
        assert_eq!(after.composite(source), Some(shot));
        assert_eq!(after.composite(CARD), document.composite(CARD));

        let made = after.composite(copy.composite).unwrap();
        let arrow = &made.tracks[0].clips[0];
        let title = &made.tracks[1].clips[0];
        assert_eq!(made.name, name);
        assert_eq!(made.duration, TimeCode(length));
        assert!(layers(shot).all(|old| ![arrow.id, title.id].contains(&old.id)));
        assert_eq!(title.parent_clip(), Some(arrow.id));
        assert_eq!(made.template_fields, selected(&names(arrow.id, title.id)));
        assert_eq!(
            fields(&after, copy.composite).unwrap(),
            edits(arrow.id, title.id)
        );
        assert_eq!(
            arrow.effects[0].keyframes[SHAPE_DRAWN],
            curve(&[(length - 10, 10_000), (length - 1, 0)])
        );
        source = copy.composite;
        document = after;
    }
}

fn animated_fill() -> Operation {
    use kinewright_core::{SHAPE_EFFECT, SHAPE_FILL, ShapeKind};

    let fill = effect(1, SHAPE_EFFECT, SHAPE_FILL[0], &[(0, 10), (59, 200)]);
    Operation::AddShapeClip {
        track: TrackId(2),
        timeline_start: TimeCode::ZERO,
        duration: TimeCode(60),
        shape: ShapeKind::Rectangle,
        effects: vec![fill],
    }
}

#[test]
fn replacing_a_named_animated_fill_allows_a_different_length() {
    use kinewright_core::{SHAPE_FILL, ShapeLook};

    let mut document = card(tracks(1).chain([animated_fill()]));
    choose(&mut document, &[(BAR, "Accent")]);
    let shot = document.composite(CARD).unwrap();
    let original = &shot.tracks[0].clips[0];
    let accent = |value| Field::Color {
        clip: named_part(shot, "Accent").unwrap().clip,
        value,
    };
    let place = |field, length| {
        plan(
            &document,
            CARD,
            "Copy",
            TimeCode(100),
            None,
            &[field],
            Some(TimeCode(length)),
        )
    };
    let same = accent(ShapeLook::at(original, TimeCode::ZERO).fill);
    assert!(place(same.clone(), 80).is_err());
    let plan = place(same, 60).unwrap();
    let after = applied(&document, &plan);
    assert_eq!(
        after.composite(plan.composite).unwrap().tracks[0].clips[0].effects,
        original.effects
    );

    let plan = place(accent(TEAL), 80).unwrap();
    let after = applied(&document, &plan);
    after.validate().unwrap();
    assert_eq!(after.composite(CARD), Some(shot));
    let made = after.composite(plan.composite).unwrap();
    assert_eq!(made.duration, TimeCode(80));
    let back = &made.tracks[0].clips[0];
    assert!(!back.effects[0].keyframes.contains_key(SHAPE_FILL[0]));
    for frame in [0, 59, 79] {
        assert_eq!(ShapeLook::at(back, TimeCode(frame)).fill, TEAL);
    }
    let hold = hold_with_fields(shot, &[accent(TEAL)]).unwrap();
    assert_eq!(
        (hold.start, hold.end, hold.minimum_duration),
        (TimeCode(0), TimeCode(60), TimeCode(1))
    );
    let one_frame = place(accent(TEAL), 1).unwrap();
    applied(&document, &one_frame).validate().unwrap();
}

#[test]
fn a_recoloured_parent_keeps_its_exit_and_its_titles_word_reveal() {
    let mut exit = effect(2, "transform", "x_percent", &[(50, 0), (59, 100)]);
    fit(&mut exit, 0, 9, 60);
    let title = Title {
        text: "Guest".to_owned(),
        words_revealed_curve: Some(Box::new(curve(&[(0, 0), (14, 1)]))),
        ..Title::default()
    };
    let document = card(tracks(2).chain([
        animated_fill(),
        Operation::AddEffect {
            clip: BAR,
            effect: exit,
        },
        words(3, 0, 60, title),
        Operation::SetClipParent {
            clip: NAME,
            parent: Some(BAR),
            keep_at: None,
            offset: None,
        },
    ]));
    let changes = [
        Field::Color {
            clip: BAR,
            value: RED,
        },
        title_text(NAME, "Ada King Lovelace"),
    ];
    let shot = document.composite(CARD).unwrap();
    let hold = hold_with_fields(shot, &changes).unwrap();
    assert_eq!((hold.start, hold.end), (TimeCode(14), TimeCode(50)));
    let plan = plan(
        &document,
        CARD,
        "Copy",
        TimeCode(100),
        None,
        &changes,
        Some(TimeCode(80)),
    )
    .unwrap();
    let after = applied(&document, &plan);
    after.validate().unwrap();
    assert_eq!(after.composite(CARD), Some(shot));
    let copy = after.composite(plan.composite).unwrap();
    let parent = &copy.tracks[0].clips[0];
    let child = &copy.tracks[1].clips[0];
    assert_eq!(child.parent_clip(), Some(parent.id));
    let exit = &parent.effects[1].keyframes["x_percent"];
    assert_eq!(exit.keyframes, curve(&[(70, 0), (79, 100)]).keyframes);
    assert!(exit.motion.is_some());
    let title = child.content.title().unwrap();
    assert_eq!(
        title.words_revealed_curve.as_deref(),
        Some(&curve(&[(0, 0), (14, 3)]))
    );
}
