//! New words that meet another title only on its way in or out.

use kinewright_core::{
    Lettering, MatteChannel, ParticlePreset, TextMove, TextOffsets, TextUnit, TrackMatte,
};

use super::*;

const PLATE: ClipId = ClipId(4);

fn percent(id: u64, parameter: &str, keys: &[(i64, i64)]) -> Effect {
    effect(id, "transform", parameter, keys)
}

fn edit(document: &mut Document, steps: impl IntoIterator<Item = Operation>) {
    for step in steps {
        step.inside(CARD).apply(document).unwrap();
    }
}

/// The score starts in the row of the name and is clear of it from frame 20.
fn rising_score() -> Document {
    let mut document = result();
    let rise = percent(5, "y_percent", &[(0, 0), (20, -40)]);
    edit(&mut document, [add_effect(SCORE, rise)]);
    document
}

fn found(document: &Document, changes: &[Field]) -> Vec<TextOverlap> {
    copy(document, "Copy", changes).unwrap().text_overlaps
}

fn too_long() -> [Field; 1] {
    [title_text(NAME, TOO_LONG)]
}

#[test]
fn a_clash_that_is_over_before_the_hold_is_reported_and_still_placed() {
    let mut document = rising_score();
    choose(&mut document, &[(NAME, "Winner surname")]);
    assert!(found(&document, &[title_text(NAME, FITS)]).is_empty());

    let plan = copy(&document, "Copy", &too_long()).unwrap();
    let [overlap] = plan.text_overlaps.as_slice() else {
        panic!("one pair clashes: {:?}", plan.text_overlaps);
    };
    assert_eq!((overlap.first, overlap.second), (NAME, SCORE));
    assert_eq!(overlap.first_label, "Winner surname");
    assert_eq!(overlap.second_label, "Layer 2");
    // The name is not there at frame 0 and only faint at frame 1, and the score
    // has left its row well before frame 10.
    assert!((2..8).contains(&overlap.at.0), "{overlap:?}");
    let after = applied(&document, &plan);
    title(&mut document, NAME).text = TOO_LONG.into();
    assert_eq!(look(&after, plan.composite), look(&document, CARD));
}

#[test]
fn a_clash_in_the_exit_keeps_its_distance_from_the_end() {
    let mut document = result();
    let fall = percent(5, "y_percent", &[(40, -40), (59, 0)]);
    edit(&mut document, [add_effect(SCORE, fall)]);
    let mut from_the_end = Vec::new();
    for duration in [45, 60, 400].map(TimeCode) {
        let at = TimeCode(100);
        let plan = plan(
            &document,
            CARD,
            "Copy",
            at,
            None,
            &too_long(),
            Some(duration),
        )
        .unwrap();
        assert_eq!(plan.text_overlaps.len(), 1, "{duration}");
        from_the_end.push(duration.0 - plan.text_overlaps[0].at.0);
    }
    assert!((1..10).contains(&from_the_end[0]), "{from_the_end:?}");
    assert!(from_the_end.iter().all(|frames| *frames == from_the_end[0]));
}

#[test]
fn pairs_on_the_still_frame_come_first_and_keep_that_frame() {
    // The name meets the round for good, and the score only as it leaves.
    let mut document = rising_score();
    title(&mut document, ROUND).position = TitlePosition::Center;
    let aside = still(1, "transform", &[("x_percent", 25)]);
    edit(&mut document, [add_effect(ROUND, aside)]);
    let hold = hold_with_fields(document.composite(CARD).unwrap(), &too_long()).unwrap();
    let forward = found(&document, &too_long());
    let pairs: Vec<_> = forward.iter().map(|it| (it.first, it.second)).collect();
    assert_eq!(pairs, [(NAME, ROUND), (NAME, SCORE)]);
    assert_eq!(forward[0].at, hold.start);
    assert!(forward[1].at < hold.start, "{forward:?}");

    // The order of the tracks changes nothing.
    document.composites[0].tracks.reverse();
    assert_eq!(found(&document, &too_long()), forward);
}

#[test]
fn an_overlap_the_original_already_had_on_that_frame_is_not_new() {
    let mut document = rising_score();
    title(&mut document, NAME).text = TOO_LONG.into();
    for unchanged in [
        vec![],
        fields(&document, CARD).unwrap(),
        vec![title_text(ROUND, "Semifinal two")],
        vec![title_text(NAME, FITS)],
        vec![title_text(NAME, " ")],
    ] {
        assert!(found(&document, &unchanged).is_empty(), "{unchanged:?}");
    }
    let wider = found(&document, &[title_text(SCORE, "10")]);
    assert_eq!(wider.len(), 1);
}

#[test]
fn a_graphic_that_never_holds_still_is_checked_too() {
    let mut drifting = result();
    let drift = percent(5, "y_percent", &[(0, 0), (59, 1)]);
    edit(&mut drifting, [add_effect(NAME, drift)]);
    let shot = drifting.composite(CARD).unwrap();
    assert!(hold_with_fields(shot, &too_long()).is_err());
    assert_eq!(found(&drifting, &too_long()).len(), 1);
    assert!(found(&drifting, &[title_text(NAME, FITS)]).is_empty());

    // Moving pictures that are not text do not hide a clash either.
    let mut document = rising_score();
    edit(
        &mut document,
        [Operation::AddParticleClip {
            track: TrackId(UNDER),
            timeline_start: TimeCode(0),
            duration: TimeCode(60),
            preset: ParticlePreset::Dust,
            effects: Vec::new(),
        }],
    );
    let shot = document.composite(CARD).unwrap();
    assert!(hold_with_fields(shot, &too_long()).is_err());
    assert_eq!(found(&document, &too_long()).len(), 1);
}

#[test]
fn a_name_carried_past_the_score_by_its_parent_is_reported() {
    let follow = Operation::SetClipParent {
        clip: NAME,
        parent: Some(PLATE),
        keep_at: Some(TimeCode(30)),
        offset: None,
    };
    let mut document = result();
    let away = still(5, "transform", &[("y_percent", -40)]);
    let rise = percent(1, "y_percent", &[(0, -40), (20, 0)]);
    edit(
        &mut document,
        [
            add_effect(SCORE, away),
            solid(UNDER, 0, 60, TEAL),
            add_effect(PLATE, rise),
            follow,
        ],
    );
    assert!(found(&document, &[title_text(NAME, FITS)]).is_empty());
    let clash = found(&document, &too_long());
    assert_eq!(clash.len(), 1);
    assert!((1..8).contains(&clash[0].at.0), "{clash:?}");

    // A parent goes on moving its layers after its own last frame.
    let plate = layer(&mut document, PLATE);
    plate.source_range.end = TimeCode(3);
    let late = curve(&[(20, 0), (40, -40)]);
    let keys = &mut plate.effects[0].keyframes;
    keys.insert("y_percent".to_owned(), late);
    let clash = found(&document, &too_long());
    assert_eq!(clash.len(), 1);
    assert!(clash[0].at.0 > 30, "{clash:?}");
}

#[test]
fn the_clearest_moment_of_a_clash_is_reported() {
    // The two share a row from frame 0 to 30, while the score goes from hardly
    // visible to solid.
    let mut document = result();
    let leave = percent(5, "y_percent", &[(30, 0), (31, -40)]);
    let appear = effect(6, "opacity", "percent", &[(0, 0), (30, 100)]);
    edit(
        &mut document,
        [add_effect(SCORE, leave), add_effect(SCORE, appear)],
    );
    assert_eq!(found(&document, &too_long())[0].at, TimeCode(30));

    // Nobody sees a clash with a score that appears once it is out of the way.
    let late = effect(6, "opacity", "percent", &[(31, 0), (40, 100)]);
    layer(&mut document, SCORE).effects[2] = late;
    assert!(found(&document, &too_long()).is_empty());
}

#[test]
fn a_clash_in_a_short_stop_before_the_hold_is_reported() {
    // The score stops in the row of the name from frame 5 to 15. The name has
    // faded in by frame 7, and nothing changes from there until 15.
    let mut document = result();
    let stop = [(0, 40), (5, 0), (15, 0), (20, -40)];
    edit(
        &mut document,
        [add_effect(SCORE, percent(5, "y_percent", &stop))],
    );
    assert_eq!(found(&document, &too_long())[0].at, TimeCode(7));
}

#[test]
fn a_long_animation_is_checked_at_even_steps() {
    use crate::graphic_copy::overlap::evenly;

    let ranges = [2..5, 9..10, 20..26];
    let all: Vec<_> = ranges.iter().cloned().flatten().collect();
    for limit in [10, 11, usize::MAX] {
        assert_eq!(evenly(&ranges, limit), all);
    }
    assert_eq!(evenly(&ranges, 5), [2, 4, 20, 22, 24]);
    assert_eq!(evenly(&ranges, 1), [2]);
    assert!(evenly(&ranges, 0).is_empty() && evenly(&[], 5).is_empty());
    let longest = evenly(std::slice::from_ref(&(0..i64::MAX)), 1_000);
    assert_eq!(longest.len(), 1_000);
    assert!(longest.is_sorted() && longest[999] > i64::MAX / 1_000 * 998);
}

#[test]
fn a_box_that_is_not_where_the_letters_are_is_not_reported() {
    let clip = SCORE;
    let clash = found(&rising_score(), &too_long());
    assert_eq!(clash.len(), 1);

    // Words that wait for their turn until the score is out of the way.
    let mut document = rising_score();
    title(&mut document, clip).text = "0 0".into();
    title(&mut document, clip).words_revealed_curve = Some(Box::new(curve(&[(0, 1), (20, 2)])));
    assert!(found(&document, &too_long()).is_empty());

    // Letters that still fly in on their own.
    let mut document = rising_score();
    title(&mut document, clip).lettering = Some(Box::new(Lettering {
        entrance: Some(TextMove {
            unit: TextUnit::Letter,
            order: kinewright_core::TextOrder::Forwards,
            delay_hundredths: 0,
            length_frames: 20,
            offsets: TextOffsets {
                x_hundredths: 500,
                ..TextOffsets::REST
            },
            easing: KeyframeInterpolation::Linear,
        }),
        ..Lettering::default()
    }));
    assert!(found(&document, &too_long()).is_empty());

    // They have landed while the score is still in the row.
    let lettering = title(&mut document, clip).lettering.as_mut().unwrap();
    lettering.entrance.as_mut().unwrap().length_frames = 3;
    assert_eq!(found(&document, &too_long())[0].at, TimeCode(3));
}

#[test]
fn a_score_still_changing_its_spacing_has_no_fixed_box() {
    let clip = SCORE;
    let mut document = rising_score();
    title(&mut document, clip).lettering = Some(Box::new(Lettering {
        spacing_curve: Some(curve(&[(0, 0), (20, 200)])),
        ..Lettering::default()
    }));
    assert!(found(&document, &too_long()).is_empty());
}

#[test]
fn a_matted_score_and_a_score_used_as_a_matte_are_both_skipped() {
    let clip = SCORE;
    let matte = |clip, track| Operation::SetClipTrackMatte {
        clip,
        matte: Some(TrackMatte {
            track: TrackId(track),
            channel: MatteChannel::Alpha,
            invert: false,
        }),
    };
    for step in [matte(clip, UNDER), matte(ROUND, 4)] {
        let mut document = rising_score();
        edit(&mut document, [solid(UNDER, 0, 60, TEAL), step]);
        assert!(found(&document, &too_long()).is_empty());
    }
}

#[test]
fn a_shift_by_an_adjustment_during_the_clash_suppresses_the_warning() {
    let mut document = rising_score();
    let shift = percent(1, "x_percent", &[(18, 10), (19, 0)]);
    edit(&mut document, [adjustment(OVER, shift)]);
    assert!(found(&document, &too_long()).is_empty());
}

/// Many layers, every one of them edited and moving for an hour.
#[test]
fn an_hour_of_crowded_movement_gets_the_same_answer_twice() {
    let mut document = Document {
        resolution: (1_280, 720),
        ..Document::default()
    };
    let length = 108_000;
    let mut steps = vec![lane(2, TrackKind::Video, "Layer")];
    let titles = 40;
    for index in 0..titles {
        let track = 10 + index;
        steps.push(lane(track, TrackKind::Video, "Layer"));
        steps.push(words(track, 0, length, line("0", 0, TitleAlignment::Left)));
        let place = (index.cast_signed() % 20) * 4 - 40;
        let drift = percent(1, "y_percent", &[(0, place), (length - 1, place + 1)]);
        steps.push(add_effect(ClipId(index + 1), drift));
    }
    let mut operations = vec![
        lane(1, TrackKind::Video, "Main"),
        Operation::AddComposite {
            composite: CARD,
            name: "Wall".to_owned(),
        },
    ];
    operations.extend(steps.into_iter().map(|step| step.inside(CARD)));
    apply_batch(&mut document, &operations).unwrap();
    let long: Vec<_> = (1..=titles)
        .map(|id| title_text(ClipId(id), "A much longer line of words"))
        .collect();
    let first = found(&document, &long);
    // Two titles share each row.
    let pairs: Vec<_> = first.iter().map(|it| (it.first.0, it.second.0)).collect();
    let rows: Vec<_> = (1..=titles / 2).map(|id| (id, id + titles / 2)).collect();
    assert_eq!(pairs, rows);
    assert!(first.iter().all(|pair| pair.at.0 < length));
    assert_eq!(found(&document, &long), first);
}

#[test]
fn a_titles_own_letter_moves_leave_samples_for_the_other_pairs() {
    let document = result();
    let shot = document.composite(CARD).unwrap();
    let round = layers(shot).find(|clip| clip.id == ROUND).unwrap();
    // Supply the interval when all the letters would be at rest.
    // This box joins and leaves the comparison only at those two times.
    let frames = crate::graphic_copy::timing::changing_frames(
        shot,
        std::iter::once((round, 23..37)),
        std::iter::empty(),
    )
    .unwrap();
    assert_eq!(frames.still, [0..1, 23..24, 37..38]);
    assert!(frames.moving.is_empty());
}

#[test]
fn a_centred_entrance_counts_letters_on_each_line_separately() {
    let mut document = result();
    let name = title(&mut document, NAME);
    name.lettering = Some(Box::new(Lettering {
        entrance: Some(TextMove {
            unit: TextUnit::Letter,
            order: kinewright_core::TextOrder::FromCenter,
            delay_hundredths: 300,
            length_frames: 10,
            offsets: TextOffsets {
                x_hundredths: 500,
                ..TextOffsets::REST
            },
            easing: KeyframeInterpolation::Linear,
        }),
        ..Lettering::default()
    }));
    let lines = format!("{TOO_LONG}\n{TOO_LONG}");
    name.set_text(lines.clone());
    let rest = name.text_at_rest(TimeCode(60), (1280, 720)).unwrap();
    name.set_text("Surname".to_owned());
    let plan = copy(&document, "Copy", &[title_text(NAME, &lines)]).unwrap();
    let hold = hold_with_fields(
        document.composite(CARD).unwrap(),
        &[title_text(NAME, &lines)],
    )
    .unwrap();
    assert!(rest.contains(&hold.start.0));
    assert!(
        plan.text_overlaps.iter().any(|warning| {
            (warning.first, warning.second, warning.at) == (NAME, SCORE, hold.start)
        }),
        "{:?}",
        plan.text_overlaps
    );
}

#[test]
fn brief_motion_leaves_room_to_check_more_stops() {
    use crate::graphic_copy::{overlap::samples, timing::Frames};

    let mut frames = Frames {
        still: (0..5).map(|n| n * 10..n * 10 + 1).collect(),
        moving: vec![2..3, 12..13],
    };
    assert_eq!(
        samples(&frames, 7).collect::<Vec<_>>(),
        [0, 10, 20, 30, 40, 2, 12]
    );
    frames.moving[1] = 12..17;
    assert_eq!(samples(&frames, 5).collect::<Vec<_>>(), [0, 20, 2, 13, 15]);
}

#[test]
fn repeated_held_keys_do_not_consume_overlap_samples() {
    use kinewright_core::ProtectedFrames;

    let mut document = result();
    let round = layer(&mut document, ROUND);
    let keys: Vec<_> = (0..50)
        .map(|at| (at, if (30..40).contains(&at) { 10 } else { 0 }))
        .collect();
    let mut pan = percent(5, "x_percent", &keys);
    let curve = pan.keyframes.get_mut("x_percent").unwrap();
    for key in &mut curve.keyframes {
        key.interpolation = KeyframeInterpolation::Hold;
    }
    curve
        .fit_motion(
            ProtectedFrames {
                intro: 49,
                outro: 0,
            },
            TimeCode(60),
            TimeCode(60),
        )
        .unwrap();
    round.effects.push(pan);
    let shot = document.composite(CARD).unwrap();
    let round = layers(shot).find(|clip| clip.id == ROUND).unwrap();
    let frames = crate::graphic_copy::timing::changing_frames(
        shot,
        std::iter::once((round, 0..60)),
        std::iter::empty(),
    )
    .unwrap();
    assert_eq!(frames.still, [0..1, 30..31, 40..41]);
    assert!(frames.moving.is_empty());
}

#[test]
fn export_masks_and_keys_do_not_prove_two_text_boxes_collide() {
    let original = rising_score();
    assert_eq!(found(&original, &too_long()).len(), 1);
    for (name, parameter) in [("mask", "width_percent"), ("chroma_key", "key_red")] {
        let mut document = original.clone();
        let effect = effect(6, name, parameter, &[(0, 10), (20, 100)]);
        edit(&mut document, [add_effect(SCORE, effect)]);
        assert!(found(&document, &too_long()).is_empty(), "{name}");
    }
}
